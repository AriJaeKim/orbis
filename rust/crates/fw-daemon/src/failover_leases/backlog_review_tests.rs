//! Lost witness records, `/close` against rollback, the lease size limit and the
//! claim log invariants.
use super::backlog_log::{ClaimRecord, lease_digest};
use super::backlog_log_tests::{claim, claims, enable, local, peer};
use super::coordinator::boot_clock_tests::{POLL_MS, advance, link, witnessed};
use super::tests::{has_claim, pair, transfer};
use super::*;
use crate::backlog::{Entry, Ledger, seam::{self, At}};
use serde_json::{Value, json};

fn database(b: &WorkloadBalancer) -> rusqlite::Connection {
    rusqlite::Connection::open(b.state_dir().join("backlog.sqlite3")).unwrap()
}

fn lease(b: &WorkloadBalancer) -> Lease {
    b.fence.read().unwrap().local.lease.unwrap()
}

/// Adds schedule reservations until the lease has less than `room` bytes left.
fn fill(b: &WorkloadBalancer, room: usize) {
    b.fence
        .change(|state| {
            let held = state.local.lease.as_mut()?;
            let mut size = serde_json::to_vec(held).unwrap().len();
            for n in 0.. {
                if size + room >= MAX_BYTES - 1024 {
                    break;
                }
                let key = format!("{n:032x}");
                size += key.len() + 5;
                held.claims.insert(key, 1);
            }
            Some(())
        })
        .unwrap();
}

#[test]
fn a_lost_witness_record_never_hands_claims_to_a_computer_that_may_be_behind() {
    let (a, b, wa, _) = witnessed();
    let ids = enable(&a.b, 1);
    enable(&b.b, 1);
    link(&a, &b, false);
    advance(&a, &b, POLL_MS);
    a.poll();
    // Only the record carries this claim to the excluded computer.
    let (status, body) = claim(&a.b, &ids[0]);
    assert_eq!(status, 200, "{body}");
    wa.delete();
    wa.set_up(false);
    for _ in 0..30 {
        advance(&a, &b, POLL_MS);
        assert!(!b.poll());
    }
    assert!(b.b.leadership().is_none());
    assert_ne!(claim(&b.b, &ids[0]).0, 200);
}

#[test]
fn a_returning_owner_with_a_newer_lease_still_waits_for_the_owner_on_record() {
    let (a, b, _, _) = witnessed();
    link(&a, &b, false);
    advance(&a, &b, POLL_MS);
    a.poll();
    let mut state = b.b.fence.read().unwrap();
    let old = state.local.lease.as_mut().unwrap();
    old.epoch += 1_000;
    let mut next = old.clone();
    next.owner_node.clone_from(&state.local.node_id);
    let mut waited_ms = 0;
    while b.b.fence.vote(&state, next.clone(), || {}, || Some(())).is_none() {
        assert!(waited_ms <= 4 * TTL_SECS * MS_PER_SEC, "never voted");
        advance(&a, &b, POLL_MS);
        waited_ms += POLL_MS;
    }
    assert!(waited_ms >= TTL_SECS * MS_PER_SEC, "waited {waited_ms} ms");
}

#[test]
fn undoing_an_unconfirmed_release_keeps_a_later_close() {
    let (a, b) = pair();
    let ids = enable(&a, 2);
    enable(&b, 2);
    let (status, first) = claim(&a, &ids[0]);
    assert_eq!(status, 200, "{first}");
    let (old, new) = (a.clone(), b.clone());
    seam::once(At::Publish, move || transfer(&old, &new));
    let request = json!({"lease_id": first["lease_id"], "claim_fence_epoch": 1});
    let (status, body) = local(&a, &format!("{}/release", ids[0]), &request);
    assert_eq!((status, &body["error"]["code"]), (503, &json!("replication_unconfirmed")), "{body}");

    let close = json!({"status": "done", "receipt": {"kind": "merged_pr", "reference": "orbis#1",
        "at": "2026-01-01T00:00:00Z", "note": "merged"}})
    .to_string();
    let raw = format!(
        "POST /v1/backlog/{}/close HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{close}",
        ids[0],
        close.len()
    );
    let store = crate::feature_requests::FeatureRequestStore::new(a.state_dir());
    let reply = crate::backlog::respond(&crate::http::parse(raw.as_bytes()).unwrap(), Some(&store));
    assert_eq!(reply.status, 200, "{}", String::from_utf8_lossy(&reply.body));

    transfer(&b, &a);
    let (status, body) = claim(&a, &ids[1]);
    assert_eq!(status, 200, "{body}");
    let row: (String, Option<String>) = database(&a)
        .query_row("SELECT status,terminal_receipt_json FROM backlog_items WHERE id=?", [&ids[0]], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(row.0, "done");
    assert!(row.1.unwrap().contains("orbis#1"));
    assert_eq!(claim(&a, &ids[0]).0, 409);
}

#[test]
fn a_claim_that_the_whole_lease_cannot_carry_is_never_staged() {
    let (a, b) = pair();
    let ids = enable(&a, 2);
    enable(&b, 2);
    let (status, first) = claim(&a, &ids[0]);
    assert_eq!(status, 200, "{first}");
    fill(&a, 3_000);
    let before = claims(&a);
    let (status, body) = claim(&a, &ids[1]);
    assert_eq!((status, &body["error"]["code"]), (503, &json!("claim_log_full")), "{body}");
    assert_eq!(claims(&a), before);
    let marks: i64 = database(&a)
        .query_row("SELECT count(*) FROM replicated_claims", [], |r| r.get(0))
        .unwrap();
    assert_eq!(marks, 1);
    // A schedule reservation may not take the room that settlement needs.
    assert!(a.reserve_launch("backlog", "launch", 1).is_err());
    let request = json!({"lease_id": first["lease_id"], "claim_fence_epoch": 1});
    let (status, body) = local(&a, &format!("{}/release", ids[0]), &request);
    assert_eq!(status, 200, "{body}");
}

#[test]
fn expired_claims_stop_taking_room_in_the_log() {
    let (a, b) = pair();
    let ids = enable(&a, 80);
    enable(&b, 80);
    let refused = ids.iter().find(|id| claim(&a, id).0 != 200).expect("the budget fills");
    let held = database(&a)
        .execute("UPDATE backlog_items SET claim_expires_at=0 WHERE claim_lease_id IS NOT NULL", [])
        .unwrap();
    assert!(held >= 30, "{held}");
    let (status, body) = claim(&a, refused);
    assert_eq!(status, 200, "{body}");
    let log = lease(&b).backlog.unwrap();
    assert_eq!(log.items.len(), held + 1, "ended claims keep their token");
    assert_eq!(log.items.values().filter(|r| r.lease_id.is_some()).count(), 1);
    assert!(log.items.values().all(|r| r.fence == 1));
}

#[test]
fn a_completion_grows_its_record_by_less_than_the_reserve() {
    let (a, b) = pair();
    let ids = enable(&a, 1);
    enable(&b, 1);
    let worker = json!({"host_id": "pc", "worker_id": "\"\\".repeat(64)});
    let (status, first) = local(&a, &format!("{}/claim", ids[0]), &worker);
    assert_eq!(status, 200, "{first}");
    let size = || {
        let log = lease(&b).backlog.unwrap();
        serde_json::to_vec(log.items.values().next().unwrap()).unwrap().len()
    };
    let held = size();
    let path = format!("{}/complete", ids[0]);
    for url in ["https://a\"b", "https://a\\b"] {
        let request = json!({"lease_id": first["lease_id"], "pr_url": url});
        assert_eq!(local(&a, &path, &request).0, 400, "{url}");
    }
    let request = json!({"lease_id": first["lease_id"], "head_sha": "a".repeat(64),
        "pr_url": format!("https://{}", "p".repeat(248))});
    let (status, body) = local(&a, &path, &request);
    assert_eq!(status, 200, "{body}");
    assert!(size() - held <= 2 * 1024, "grew {} bytes", size() - held);
}

#[test]
fn a_log_over_the_claim_budget_is_neither_accepted_nor_merged() {
    let closed = ClaimRecord {
        term: 3, rev: 1, fence: 1, item: "0123456789abcdef".into(), status: "done".into(),
        receipt: Some(json!({"kind": "merged_pr", "reference": "orbis#1",
            "at": "2026-01-01T00:00:00Z", "note": "r".repeat(7_800)}).to_string()),
        ..ClaimRecord::default()
    };
    let log = |range: std::ops::Range<usize>| ClaimLog {
        term: 3,
        items: range.map(|n| (format!("BL-{n:04}"), closed.clone())).collect(),
    };
    assert!(log(0..8).valid() && log(8..16).valid());
    assert!(!log(0..16).valid());
    assert!(!ClaimLog::absorb(&mut Some(log(0..8)), Some(&log(8..16))));
}

#[test]
fn a_record_never_moves_to_another_item() {
    let record = ClaimRecord {
        term: 3, rev: 2, fence: 1, item: "0123456789abcdef".into(), status: "in_progress".into(),
        worker: Some("w".into()), lease_id: Some(lease_digest("x")), ttl_ms: Some(1_000),
        ..ClaimRecord::default()
    };
    let log = |r: ClaimRecord| ClaimLog { term: 3, items: [("BL-0001".to_string(), r)].into() };
    let other = log(ClaimRecord { rev: 3, item: "fedcba9876543210".into(), ..record.clone() });
    let prior = log(record);
    assert!(!ClaimLog::covers(Some(&other), Some(&prior)));
    assert!(!ClaimLog::absorb(&mut Some(prior), Some(&other)));

    // A version that this ledger already applied is still checked.
    let (a, b) = pair();
    let ids = enable(&a, 2);
    enable(&b, 2);
    let (status, first) = claim(&a, &ids[0]);
    assert_eq!(status, 200, "{first}");
    transfer(&a, &b);
    let renew = json!({"lease_id": first["lease_id"], "claim_fence_epoch": 1});
    assert_eq!(peer(&b, "heartbeat", &ids[0], renew).0, 200);
    database(&b)
        .execute_batch(&format!(
            "DROP TRIGGER keep_identity; UPDATE backlog_items SET identity_hash='0000000000000000' WHERE id='{}'",
            ids[0]
        ))
        .unwrap();
    let before = claims(&b);
    let (status, body): (u16, Value) = claim(&b, &ids[1]);
    assert_eq!((status, &body["error"]["code"]), (503, &json!("leader_ledger_diverged")), "{body}");
    assert_eq!(claims(&b), before);
}

#[test]
fn the_documented_downgrade_keeps_launch_reservations() {
    let (a, b) = pair();
    let ids = enable(&a, 1);
    enable(&b, 1);
    a.reserve_launch("backlog", "launch", 7).unwrap();
    assert_eq!(claim(&a, &ids[0]).0, 200);
    let path = a.state_dir().join(FILE);
    let mut stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(stored["local"]["lease"].as_object_mut().unwrap().remove("backlog").is_some());
    std::fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
    assert!(lease(&a).backlog.is_none());
    assert!(has_claim(&a, "backlog", "launch"));
}

#[test]
fn a_reservation_leaves_room_for_the_real_size_of_an_unpublished_claim() {
    let (a, b) = pair();
    enable(&a, 0);
    enable(&b, 0);
    // Far larger than the fixed reserve kept per claim.
    let entry = Entry {
        repo: "orbis".into(),
        title: "wide".into(),
        file_scope: (0..50).map(|n| format!("src/{n:02}/{}", "p".repeat(200))).collect(),
        ..Entry::default()
    };
    let [id, _] = [&a, &b].map(|node| Ledger::shared(node.state_dir()).unwrap().lock().unwrap().upsert(&entry).unwrap());
    assert!(a.leadership().is_some());
    // Between the claim's commit and its publication the lease does not hold it.
    let racing = a.clone();
    let refused = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = refused.clone();
    seam::once(At::Publish, move || {
        let pending: i64 = database(&racing)
            .query_row("SELECT length(record) FROM replicated_claims WHERE acked=0", [], |r| r.get(0))
            .unwrap();
        assert!(pending > 8 * 1024, "{pending}");
        // Room for the record, but not for it and the reserves as well.
        fill(&racing, pending as usize + 2_000);
        seen.set(racing.reserve_launch("backlog", "launch", 1).is_err());
    });
    let (status, body) = claim(&a, &id);

    assert!(refused.get());
    assert!(!has_claim(&a, "backlog", "launch"));
    assert_eq!(status, 200, "{body}");
}

/// The same item on every member, holding `paths` wide paths under `src/`.
fn scoped(members: [&WorkloadBalancer; 2], title: &str, paths: usize) -> String {
    let entry = Entry {
        repo: "orbis".into(),
        title: title.into(),
        file_scope: (0..paths).map(|n| format!("src/{n:02}/{}", "p".repeat(200))).collect(),
        ..Entry::default()
    };
    let [id, _] = members
        .map(|node| Ledger::shared(node.state_dir()).unwrap().lock().unwrap().upsert(&entry).unwrap());
    id
}

#[test]
fn a_claim_that_ends_after_retirement_is_published_before_an_overlapping_grant() {
    let (a, b) = pair();
    enable(&a, 0);
    enable(&b, 0);
    let [first, second] = ["first", "second"].map(|title| scoped([&a, &b], title, 1));
    let (status, body) = claim(&a, &first);
    assert_eq!(status, 200, "{body}");
    let (racing, ended) = (a.clone(), first.clone());
    seam::once(At::Retired, move || {
        database(&racing)
            .execute("UPDATE backlog_items SET claim_expires_at=0 WHERE id=?", [ended])
            .unwrap();
    });
    let (status, body) = claim(&a, &second);
    assert_eq!(status, 200, "{body}");
    let log = lease(&b).backlog.unwrap();
    assert!(log.items[&first].lease_id.is_none(), "both overlapping claims are held");
    assert!(log.items[&second].lease_id.is_some());
}

#[test]
fn a_reservation_cannot_use_the_room_of_an_unpublished_release() {
    let (a, b) = pair();
    enable(&a, 0);
    enable(&b, 0);
    let id = scoped([&a, &b], "wide", 50);
    let (status, first) = claim(&a, &id);
    assert_eq!(status, 200, "{first}");
    let racing = a.clone();
    let refused = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = refused.clone();
    seam::once(At::Publish, move || {
        // Too little for the reserves of the held claim, plenty without its paths.
        fill(&racing, 2_000);
        seen.set(racing.reserve_launch("backlog", "launch", 1).is_err());
    });
    let request = json!({"lease_id": first["lease_id"], "claim_fence_epoch": 1});
    let (status, body) = local(&a, &format!("{id}/release"), &request);
    assert!(refused.get());
    assert!(!has_claim(&a, "backlog", "launch"));
    assert_eq!(status, 200, "{body}");
}
