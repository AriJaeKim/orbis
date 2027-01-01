use super::*;
use crate::storage::tests::TempDir;
use chrono::Duration;

#[path = "distributed_claims/atomicity_tests.rs"]
mod atomicity_tests;
use std::sync::{Arc, Barrier};

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_700_000_000 + seconds, 0).unwrap()
}
fn add(db: &mut Ledger, repo: &str, title: &str, slice: Option<&str>, scope: &[&str]) -> String {
    db.upsert(&Entry {
        repo: repo.into(),
        title: title.into(),
        slice_id: slice.map(Into::into),
        file_scope: scope.iter().map(|s| (*s).into()).collect(),
        ..Default::default()
    })
    .unwrap()
}
fn run(db: &mut Ledger, op: Op, id: Option<&str>, request: Value, seconds: i64) -> Reply {
    execute(db, op, id, request, Caller::Local, &|| at(seconds)).unwrap()
}
fn by(host: &str) -> Value {
    json!({"host_id": host, "worker_id": format!("{host}-worker"), "lease_ttl_s": 60})
}
fn status(db: &Ledger, id: &str) -> (String, Option<String>) {
    db.0.query_row("SELECT status,claim_owner_host FROM backlog_items WHERE id=?", [id], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })
    .unwrap()
}
fn kinds(db: &Ledger, id: &str) -> Vec<String> {
    let mut stmt = db.0.prepare("SELECT event_kind FROM backlog_events WHERE item_id=? ORDER BY event_id").unwrap();
    stmt.query_map([id], |r| r.get(0)).unwrap().map(|kind| kind.unwrap()).collect()
}

/// Every contender has its own connection, as separate processes would.
fn race(dir: &TempDir, contenders: usize, op: Op, id: Option<&str>, extra: Value) -> Vec<Reply> {
    let gate = Arc::new(Barrier::new(contenders));
    let threads: Vec<_> = (0..contenders)
        .map(|n| {
            let (gate, mut db) = (gate.clone(), Ledger::open(dir.path()).unwrap());
            let id = id.map(str::to_owned);
            let mut request = by(&format!("pc-{n}"));
            request.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            std::thread::spawn(move || {
                gate.wait();
                execute(&mut db, op, id.as_deref(), request, Caller::Local, &Utc::now).unwrap()
            })
        })
        .collect();
    threads.into_iter().map(|t| t.join().unwrap()).collect()
}
fn assert_one_winner(replies: &[Reply]) {
    let (won, lost): (Vec<_>, Vec<_>) = replies.iter().partition(|(status, _)| *status == 200);
    assert_eq!(won.len(), 1, "{replies:?}");
    for (status, body) in lost {
        assert_eq!(*status, 409);
        assert_eq!(body["error"], "already_claimed");
        for field in ["claimed_by_host", "worker_id", "expires_at"] {
            assert_eq!(body[field], won[0].1[field], "{field}");
        }
        assert!(body.get("lease_id").is_none());
    }
}

#[test]
fn racing_hosts_get_exactly_one_lease_for_a_task() {
    for round in 0..5 {
        let dir = TempDir::new(&format!("claim-race-{round}"));
        let id = add(&mut Ledger::open(dir.path()).unwrap(), "fw", "task", None, &[]);
        assert_one_winner(&race(&dir, 8, Op::Claim, Some(&id), json!({})));
        assert_eq!(kinds(&Ledger::open(dir.path()).unwrap(), &id), ["upsert", "lease_claimed"]);
    }
}

#[test]
fn racing_hosts_get_exactly_one_lease_for_the_last_task_of_a_slice() {
    let dir = TempDir::new("claim-next-race");
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = add(&mut db, "fw", "task", Some("s1"), &[]);
    let other = add(&mut db, "fw", "other slice", Some("s2"), &[]);
    let replies = race(&dir, 8, Op::ClaimNext, None, json!({"slice_id": "s1"}));
    assert_one_winner(&replies);
    assert_eq!(status(&db, &id).0, "in_progress");
    assert_eq!(status(&db, &other).0, "todo");
}

#[test]
fn racing_claim_next_never_hands_out_one_task_twice() {
    let dir = TempDir::new("claim-next-many");
    let mut db = Ledger::open(dir.path()).unwrap();
    for n in 0..4 {
        add(&mut db, "fw", &format!("task {n}"), Some("s"), &[&format!("src/{n}.rs")]);
    }
    let replies = race(&dir, 8, Op::ClaimNext, None, json!({"project_id": "fw", "slice_id": "s"}));
    let mut won: Vec<_> = replies.iter().filter(|r| r.0 == 200).map(|r| r.1["item"]["id"].as_str().unwrap()).collect();
    won.sort_unstable();
    assert_eq!(won, ["BL-0001", "BL-0002", "BL-0003", "BL-0004"]);
    assert!(replies.iter().filter(|r| r.0 != 200).all(|r| r.0 == 409 && r.1["error"] == "already_claimed"));
}

#[test]
fn an_expired_lease_is_taken_over_and_its_old_holder_is_refused() {
    let dir = TempDir::new("claim-expiry");
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = add(&mut db, "fw", "task", None, &[]);
    let first = run(&mut db, Op::Claim, Some(&id), by("pc-a"), 0);
    assert_eq!(first.0, 200);
    assert_eq!(first.1["item"]["status"], "in_progress");
    assert_eq!(first.1["item"]["claim_owner_host"], "pc-a");
    assert!(first.1["item"].get("claim_lease_id").is_none());
    let old = json!({"lease_id": first.1["lease_id"]});

    let early = run(&mut db, Op::Claim, Some(&id), by("pc-b"), 59);
    assert_eq!((early.0, &early.1["claimed_by_host"]), (409, &json!("pc-a")));
    let second = run(&mut db, Op::Claim, Some(&id), by("pc-b"), 60);
    assert_eq!((second.0, &second.1["claimed_by_host"]), (200, &json!("pc-b")));
    assert_ne!(second.1["lease_id"], first.1["lease_id"]);

    for op in [Op::Heartbeat, Op::Release, Op::Complete] {
        let reply = run(&mut db, op, Some(&id), old.clone(), 61);
        assert_eq!((reply.0, &reply.1["error"]), (409, &json!("lease_mismatch")), "{op:?}");
    }
    assert_eq!(status(&db, &id), ("in_progress".into(), Some("pc-b".into())));
    assert_eq!(kinds(&db, &id), ["upsert", "lease_claimed", "lease_expired", "lease_claimed"]);
}

#[test]
fn a_heartbeat_renews_a_live_lease_only() {
    let dir = TempDir::new("claim-heartbeat");
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = add(&mut db, "fw", "task", None, &[]);
    let lease = run(&mut db, Op::Claim, Some(&id), by("pc-a"), 0).1["lease_id"].clone();
    let beat = |ttl: i64| json!({"lease_id": lease, "extend_ttl_s": ttl});
    let renewed = run(&mut db, Op::Heartbeat, Some(&id), beat(100), 50);
    assert_eq!(renewed, (200, json!({"ok": true, "id": id, "expires_at": at(150).to_rfc3339()})));
    // A shorter renewal does not shorten the lease.
    assert_eq!(run(&mut db, Op::Heartbeat, Some(&id), beat(30), 51).1["expires_at"], json!(at(150).to_rfc3339()));
    assert_eq!(run(&mut db, Op::Claim, Some(&id), by("pc-b"), 149).0, 409);
    let wrong = run(&mut db, Op::Heartbeat, Some(&id), json!({"lease_id": "x"}), 149);
    assert_eq!((wrong.0, &wrong.1["error"]), (409, &json!("lease_mismatch")));
    let late = run(&mut db, Op::Heartbeat, Some(&id), beat(100), 150);
    assert_eq!((late.0, &late.1["error"]), (409, &json!("lease_expired")));
    assert_eq!(status(&db, &id), ("todo".into(), None));
}

#[test]
fn release_needs_the_lease_or_force() {
    let dir = TempDir::new("claim-release");
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = add(&mut db, "fw", "task", None, &[]);
    let lease = run(&mut db, Op::Claim, Some(&id), by("pc-a"), 0).1["lease_id"].clone();
    assert_eq!(execute(&mut db, Op::Release, Some(&id), json!({}), Caller::Local, &|| at(1)), Err(Error::Invalid));
    assert_eq!(run(&mut db, Op::Release, Some(&id), json!({"lease_id": "x"}), 1).0, 409);
    assert_eq!(run(&mut db, Op::Release, Some(&id), json!({"lease_id": lease}), 1).1["item"]["status"], "todo");
    let idle = run(&mut db, Op::Release, Some(&id), json!({"force": true}), 1);
    assert_eq!((idle.0, &idle.1["error"]), (409, &json!("not_claimed")));

    let lease = run(&mut db, Op::Claim, Some(&id), by("pc-a"), 2).1["lease_id"].clone();
    let forced = run(&mut db, Op::Release, Some(&id), json!({"force": true}), 3);
    assert_eq!(forced.0, 200);
    assert_eq!(forced.1["item"]["status"], "todo");
    assert!(forced.1["item"]["claim_owner_host"].is_null());
    assert_eq!(run(&mut db, Op::Heartbeat, Some(&id), json!({"lease_id": lease}), 4).0, 409);
    assert_eq!(run(&mut db, Op::Claim, Some(&id), by("pc-b"), 4).0, 200);
    assert_eq!(kinds(&db, &id)[2..5], ["lease_released", "lease_claimed", "lease_force_released"]);
}

#[test]
fn only_the_live_lease_completes_a_task() {
    let dir = TempDir::new("claim-complete");
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = add(&mut db, "fw", "task", None, &[]);
    let lease = run(&mut db, Op::Claim, Some(&id), by("pc-a"), 0).1["lease_id"].clone();
    let done = |lease: &Value| json!({"lease_id": lease, "pr_url": "https://example.com/pull/1", "head_sha": "abcdef1"});
    for bad in [json!({"pr_url": "http://example.com"}), json!({"pr_url": "https://"}), json!({"head_sha": "main"})] {
        let mut request = done(&lease);
        request.as_object_mut().unwrap().extend(bad.as_object().unwrap().clone());
        assert_eq!(execute(&mut db, Op::Complete, Some(&id), request, Caller::Local, &|| at(1)), Err(Error::Invalid));
    }
    assert_eq!(run(&mut db, Op::Complete, Some(&id), done(&json!("x")), 1).0, 409);
    let reply = run(&mut db, Op::Complete, Some(&id), done(&lease), 1);
    assert_eq!(reply.0, 200);
    let item = &reply.1["item"];
    assert_eq!(item["status"], "done");
    assert_eq!(item["claim_pr_url"], "https://example.com/pull/1");
    assert_eq!(item["head_sha"], "abcdef1");
    assert_eq!(item["terminal_receipt_json"]["kind"], "completed_by_claim");
    let again = run(&mut db, Op::Complete, Some(&id), done(&lease), 2);
    assert_eq!((again.0, &again.1["error"]), (409, &json!("already_terminal")));
    assert_eq!(run(&mut db, Op::Claim, Some(&id), by("pc-b"), 100).0, 409);
    assert_eq!(status(&db, &id).0, "done");
}

#[test]
fn overlapping_file_scopes_are_not_leased_together() {
    let dir = TempDir::new("claim-scope");
    let mut db = Ledger::open(dir.path()).unwrap();
    let whole = add(&mut db, "fw", "directory", None, &["src"]);
    let inner = add(&mut db, "fw", "file", None, &["src/a.rs"]);
    let docs = add(&mut db, "fw", "docs", None, &["docs"]);
    let elsewhere = add(&mut db, "other", "same path, other repository", None, &["src/a.rs"]);
    assert_eq!(run(&mut db, Op::Claim, Some(&whole), by("pc-a"), 0).0, 200);
    let refused = run(&mut db, Op::Claim, Some(&inner), by("pc-b"), 0);
    assert_eq!((refused.0, &refused.1["error"], &refused.1["id"]), (409, &json!("file_scope_conflict"), &json!(whole)));
    assert!(refill_conflict(&db.0.unchecked_transaction().unwrap(), &inner, at(0)).unwrap());
    assert!(!refill_conflict(&db.0.unchecked_transaction().unwrap(), &docs, at(0)).unwrap());
    let next = |db: &mut Ledger| run(db, Op::ClaimNext, None, by("pc-b"), 0);
    assert_eq!(next(&mut db).1["item"]["id"], json!(docs));
    assert_eq!(next(&mut db).1["item"]["id"], json!(elsewhere));
    assert_eq!(next(&mut db).0, 409);
    assert_eq!(status(&db, &inner).0, "todo");
    assert_eq!(run(&mut db, Op::Claim, Some(&inner), by("pc-b"), 60).0, 200);
}

#[test]
fn a_split_parent_waits_for_its_children() {
    let dir = TempDir::new("claim-split");
    let mut db = Ledger::open(dir.path()).unwrap();
    let parent = add(&mut db, "fw", "slice", None, &[]);
    let request = json!({"parent_id": parent, "children": [
        {"title": "one", "file_scope": ["src\\a.rs"]}, {"title": "two", "priority": "P0"}]});
    let reply = run(&mut db, Op::SplitSlice, None, request.clone(), 0);
    assert_eq!((reply.0, &reply.1["slice_id"]), (200, &json!(parent)));
    assert_eq!(reply.1["items"][0]["file_scope"], json!(["src/a.rs"]));
    assert_eq!(reply.1["items"][1]["parent_id"], json!(parent));
    assert_eq!(run(&mut db, Op::Claim, Some(&parent), by("pc-a"), 0).1["error"], "not_claimable");
    for title in ["two", "one"] {
        let won = run(&mut db, Op::ClaimNext, None, by("pc-a"), 0);
        assert_eq!(won.1["item"]["title"], title);
        let id = won.1["item"]["id"].as_str().unwrap().to_owned();
        assert_eq!(run(&mut db, Op::Complete, Some(&id), json!({"lease_id": won.1["lease_id"]}), 1).0, 200);
    }
    assert_eq!(run(&mut db, Op::ClaimNext, None, by("pc-a"), 1).1["item"]["id"], json!(parent));
    assert_eq!(run(&mut db, Op::SplitSlice, None, request, 2).1["error"], "already_claimed");

    let bare = json!({"project_id": "fw", "slice_id": "s", "children": [{"title": "three"}]});
    assert_eq!(run(&mut db, Op::SplitSlice, None, bare, 2).1["items"][0]["slice_id"], "s");
    // A bad child creates nothing.
    let before: i64 = db.0.query_row("SELECT count(*) FROM backlog_items", [], |r| r.get(0)).unwrap();
    for bad in [
        json!({"project_id": "fw", "slice_id": "s", "children": []}),
        json!({"project_id": "fw", "children": [{"title": "x"}]}),
        json!({"project_id": "fw", "slice_id": "s", "children": [{"title": "x"}, {"title": "y", "file_scope": ["../z"]}]}),
    ] {
        assert_eq!(execute(&mut db, Op::SplitSlice, None, bad, Caller::Local, &|| at(2)), Err(Error::Invalid));
    }
    assert_eq!(db.0.query_row("SELECT count(*) FROM backlog_items", [], |r| r.get::<_, i64>(0)).unwrap(), before);
}

#[test]
fn claim_next_names_the_overlap_and_not_an_unrelated_lease() {
    let dir = TempDir::new("claim-next-overlap");
    let mut db = Ledger::open(dir.path()).unwrap();
    // Without a scope, and with the lease that ends first.
    let unrelated = add(&mut db, "fw", "unrelated", Some("s"), &[]);
    let holder = add(&mut db, "fw", "holder", Some("s"), &["src"]);
    let blocked = add(&mut db, "fw", "blocked", Some("s"), &["src/a.rs"]);
    assert_eq!(run(&mut db, Op::Claim, Some(&unrelated), by("pc-a"), 0).0, 200);
    assert_eq!(run(&mut db, Op::Claim, Some(&holder), by("pc-b"), 1).0, 200);
    for slice in [json!("s"), Value::Null] {
        let mut request = by("pc-c");
        request["slice_id"] = slice;
        let reply = run(&mut db, Op::ClaimNext, None, request, 2);
        assert_eq!((reply.0, &reply.1["error"]), (409, &json!("file_scope_conflict")));
        assert_eq!((&reply.1["id"], &reply.1["claimed_by_host"]), (&json!(holder), &json!("pc-b")));
    }
    assert_eq!(status(&db, &blocked).0, "todo");
}

#[test]
fn a_repeated_split_adds_nothing_and_a_child_cannot_be_split() {
    let dir = TempDir::new("claim-resplit");
    let mut db = Ledger::open(dir.path()).unwrap();
    let parent = add(&mut db, "fw", "slice", None, &[]);
    let split = |id: &str, count: usize| {
        let children: Vec<_> = (0..count).map(|n| json!({"title": format!("part {n}")})).collect();
        json!({"parent_id": id, "children": children})
    };
    let count = |db: &Ledger| db.0.query_row("SELECT count(*) FROM backlog_items", [], |r| r.get::<_, i64>(0)).unwrap();
    let first = run(&mut db, Op::SplitSlice, None, split(&parent, 2), 0);
    assert_eq!(first.0, 200);
    let retry = run(&mut db, Op::SplitSlice, None, split(&parent, 2), 1);
    assert_eq!((retry.0, &retry.1["error"], &retry.1["id"]), (409, &json!("already_split"), &json!(parent)));
    let child = first.1["items"][0]["id"].as_str().unwrap();
    let nested = run(&mut db, Op::SplitSlice, None, split(child, 1), 1);
    assert_eq!((nested.0, &nested.1["error"]), (409, &json!("split_too_deep")));
    assert_eq!(count(&db), 3);

    let finish = |db: &mut Ledger| {
        let won = run(db, Op::ClaimNext, None, by("pc-a"), 2);
        let id = won.1["item"]["id"].as_str().unwrap().to_owned();
        assert_eq!(run(db, Op::Complete, Some(&id), json!({"lease_id": won.1["lease_id"]}), 2).0, 200);
    };
    finish(&mut db);
    assert_eq!(run(&mut db, Op::SplitSlice, None, split(&parent, 1), 3).1["error"], "already_split");
    finish(&mut db);
    // Finished children still count towards the limit.
    let over = run(&mut db, Op::SplitSlice, None, split(&parent, MAX_CHILDREN - 1), 3);
    assert_eq!((over.0, &over.1["error"]), (409, &json!("too_many_children")));
    assert_eq!(count(&db), 3);
    assert_eq!(run(&mut db, Op::SplitSlice, None, split(&parent, MAX_CHILDREN - 2), 3).0, 200);
}

#[test]
fn a_peer_acts_only_as_itself_and_only_on_shared_repositories() {
    let dir = TempDir::new("claim-peer");
    let mut db = Ledger::open(dir.path()).unwrap();
    let private = add(&mut db, "private", "hidden", None, &[]);
    let shared = add(&mut db, "fw", "visible", None, &[]);
    let repos = ["fw".to_owned()];
    let mut ask = |host: &str, op, id: Option<&str>, request| {
        execute(&mut db, op, id, request, Caller::Peer { host, repos: &repos }, &|| at(0))
    };
    assert_eq!(ask("pc-b", Op::Claim, Some(&private), by("pc-b")), Err(Error::Missing));
    let won = ask("pc-b", Op::ClaimNext, None, by("someone-else")).unwrap();
    assert_eq!((&won.1["item"]["id"], &won.1["claimed_by_host"]), (&json!(shared), &json!("pc-b")));
    let lease = json!({"lease_id": won.1["lease_id"]});
    for op in [Op::Heartbeat, Op::Release, Op::Complete] {
        assert_eq!(ask("pc-c", op, Some(&shared), lease.clone()).unwrap().1["error"], "lease_mismatch");
    }
    assert_eq!(ask("pc-b", Op::Release, Some(&shared), json!({"force": true})), Err(Error::Invalid));
    assert_eq!(ask("pc-c", Op::ClaimNext, None, by("pc-c")).unwrap().1["error"], "already_claimed");
    assert_eq!(ask("pc-b", Op::Heartbeat, Some(&shared), lease).unwrap().0, 200);
    let split = json!({"project_id": "private", "slice_id": "s", "children": [{"title": "x"}]});
    assert_eq!(ask("pc-b", Op::SplitSlice, None, split), Err(Error::Missing));
}

#[test]
fn requests_are_validated_and_default_to_this_computer() {
    let dir = TempDir::new("claim-validate");
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = add(&mut db, "fw", "task", None, &[]);
    for bad in [
        json!({"host_id": "pc"}),
        json!({"host_id": "pc", "worker_id": " "}),
        json!({"host_id": "a\nb", "worker_id": "w"}),
        json!({"host_id": "pc", "worker_id": "w", "lease_ttl_s": 29}),
        json!({"host_id": "pc", "worker_id": "w", "lease_ttl_s": 86401}),
        json!({"host_id": "pc", "worker_id": "w", "extra": 1}),
    ] {
        assert_eq!(execute(&mut db, Op::Claim, Some(&id), bad, Caller::Local, &|| at(0)), Err(Error::Invalid));
    }
    assert_eq!(status(&db, &id).0, "todo");
    let missing = execute(&mut db, Op::Claim, Some("BL-9999"), by("pc"), Caller::Local, &|| at(0));
    assert_eq!(missing, Err(Error::Missing));
    let won = run(&mut db, Op::Claim, Some(&id), json!({"worker_id": "w"}), 0);
    assert_eq!(won.1["claimed_by_host"].as_str(), sysinfo::System::host_name().as_deref());
    assert_eq!(won.1["expires_at"], json!((at(0) + Duration::seconds(DEFAULT_LEASE_TTL_S)).to_rfc3339()));
    assert_eq!(run(&mut db, Op::ClaimNext, None, json!({"worker_id": "w", "slice_id": "none"}), 0), (404, json!({"error": "no_open_task"})));
}

#[test]
fn a_leased_task_is_visible_without_its_secret_and_closes_cleanly() {
    let dir = TempDir::new("claim-visible");
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = add(&mut db, "fw", "task", None, &[]);
    let (_, granted) = execute(&mut db, Op::Claim, Some(&id), by("pc-a"), Caller::Local, &Utc::now).unwrap();
    let lease = granted["lease_id"].as_str().unwrap();
    let item = serde_json::to_string(&snapshot::item(&db.0, &id).unwrap()).unwrap();
    assert!(item.contains("pc-a") && !item.contains(lease), "{item}");
    let mut stmt = db.0.prepare("SELECT detail_json FROM backlog_events").unwrap();
    for row in stmt.query_map([], |r| r.get::<_, String>(0)).unwrap() {
        assert!(!row.unwrap().contains(lease));
    }
    drop(stmt);
    db.close(&id, Close {
        claim_fence_epoch: granted["claim_fence_epoch"].as_i64(),
        status: "done".into(),
        receipt: TerminalReceipt { kind: "merged_pr".into(), reference: "fw#1".into(), at: at(1), note: "merged".into() },
    })
    .unwrap();
    assert_eq!(status(&db, &id), ("done".into(), None));
}

fn add_scoped_git_entry(
    db: &mut Ledger,
    title: &str,
    scope: &[&str],
    worktree: Option<&Path>,
    head_sha: Option<&str>,
    branch: Option<&str>,
) -> String {
    db.upsert(&Entry {
        repo: "orbis".into(),
        title: title.into(),
        slice_id: Some("w0".into()),
        file_scope: scope.iter().map(|s| (*s).into()).collect(),
        worktree: worktree.map(|p| p.to_string_lossy().into_owned()),
        head_sha: head_sha.map(str::to_owned),
        branch: branch.map(str::to_owned),
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn generated_artifacts_only_overlap_passes_while_hard_source_and_hubs_reject_with_details() {
    let dir = TempDir::new("claim-policy");
    let mut db = Ledger::open(dir.path()).unwrap();
    let slice_a = add_scoped_git_entry(
        &mut db,
        "slice a",
        &[
            "rust/crates/fw-daemon/src/a.rs",
            "docs/ARCHITECTURE_MAP.md",
            "desktop/src/generated/v1-contract.ts",
        ],
        None,
        None,
        None,
    );
    let slice_b = add_scoped_git_entry(
        &mut db,
        "slice b",
        &[
            "rust/crates/fw-daemon/src/b.rs",
            "docs/ARCHITECTURE_MAP.md",
            "desktop/src/generated/v1-contract.ts",
        ],
        None,
        None,
        None,
    );
    let hub_holder = add_scoped_git_entry(&mut db, "hub a", &["rust/Cargo.toml"], None, None, None);
    let hub_contender =
        add_scoped_git_entry(&mut db, "hub b", &["rust/Cargo.toml"], None, None, None);
    let hard_contender = add_scoped_git_entry(
        &mut db,
        "hard b",
        &["rust/crates/fw-daemon/src/a.rs"],
        None,
        None,
        None,
    );

    assert_eq!(run(&mut db, Op::Claim, Some(&slice_a), by("pc-a"), 0).0, 200);
    assert!(!refill_conflict(&db.0.unchecked_transaction().unwrap(), &slice_b, at(1)).unwrap());
    assert_eq!(run(&mut db, Op::Claim, Some(&slice_b), by("pc-b"), 1).0, 200);

    let hard = run(&mut db, Op::Claim, Some(&hard_contender), by("pc-c"), 2);
    assert_eq!(hard.0, 409);
    assert_eq!(hard.1["error"], "file_scope_conflict");
    assert_eq!(hard.1["id"], slice_a);
    assert_eq!(hard.1["claimed_by_host"], "pc-a");
    assert_eq!(hard.1["worker_id"], "pc-a-worker");
    assert_eq!(hard.1["holder"]["id"], slice_a);
    assert_eq!(hard.1["conflicting_paths"], json!(["rust/crates/fw-daemon/src/a.rs"]));
    assert_eq!(hard.1["conflicts"][0]["class"], "hard_source");
    assert_eq!(hard.1["conflict_source"], "file_scope");

    assert_eq!(run(&mut db, Op::Claim, Some(&hub_holder), by("pc-d"), 3).0, 200);
    let hub = run(&mut db, Op::Claim, Some(&hub_contender), by("pc-e"), 4);
    assert_eq!(hub.0, 409);
    assert_eq!(hub.1["error"], "file_scope_conflict");
    assert_eq!(hub.1["id"], hub_holder);
    assert_eq!(hub.1["conflicting_paths"], json!(["rust/Cargo.toml"]));
    assert_eq!(hub.1["conflicts"][0]["class"], "implicit_hub_lock");
}

#[test]
fn a_missing_commit_allows_a_claim_but_a_broken_repo_does_not() {
    use crate::merge_train::test_repo::{TempDir as GitTempDir, commit_branch_change, init_base_repo};

    let git_dir = GitTempDir::new().unwrap();
    let base = init_base_repo(git_dir.path());
    let held = commit_branch_change(git_dir.path(), &base, "held", "shared.txt", "one\n");
    let db_dir = TempDir::new("claim-probe-errors");
    let shared = Mutex::new(Ledger::open(db_dir.path()).unwrap());
    let [holder, unpushed, blocked] = {
        let mut db = shared.lock().unwrap();
        [("holder", held.as_str()), ("unpushed", &"d".repeat(40)), ("blocked", base.as_str())]
            .map(|(title, sha)| add_scoped_git_entry(&mut db, title, &[], Some(git_dir.path()), Some(sha), None))
    };
    let claim = |id: &str, host: &str| {
        execute(&shared, Op::Claim, Some(id), by(host), Caller::Local, &|| at(0))
    };
    assert_eq!(claim(&holder, "pc-a").unwrap().0, 200);
    // Another host's commit that was never fetched here cannot be probed, so the claim stands.
    assert_eq!(claim(&unpushed, "pc-b").unwrap().0, 200);

    std::fs::write(git_dir.path().join(".git/config"), "[core\n").unwrap();
    assert!(matches!(claim(&blocked, "pc-c"), Err(Error::Unavailable)));
    assert_eq!(status(&shared.lock().unwrap(), &blocked).1, None);
}

#[test]
fn a_holder_with_an_invalid_ref_does_not_block_other_claims() {
    use crate::merge_train::test_repo::{TempDir as GitTempDir, commit_branch_change, init_base_repo};

    let git_dir = GitTempDir::new().unwrap();
    let base = init_base_repo(git_dir.path());
    let change = |branch: &str, text: &str| commit_branch_change(git_dir.path(), &base, branch, "shared.txt", text);
    let (one, two) = (change("one", "one\n"), change("two", "two\n"));
    let db_dir = TempDir::new("claim-invalid-holder-ref");
    let shared = Mutex::new(Ledger::open(db_dir.path()).unwrap());
    let [bad_holder, valid, overlapping, bad_candidate] = {
        let mut db = shared.lock().unwrap();
        [
            ("bad holder", None, Some("fix(foo)")),
            ("valid", Some(one.as_str()), None),
            ("overlapping", Some(two.as_str()), None),
            ("bad candidate", None, Some("fix(bar)")),
        ]
        .map(|(title, sha, branch)| add_scoped_git_entry(&mut db, title, &[], Some(git_dir.path()), sha, branch))
    };
    let claim = |id: &str, host: &str| {
        execute(&shared, Op::Claim, Some(id), by(host), Caller::Local, &|| at(0))
    };
    assert_eq!(claim(&bad_holder, "pc-a").unwrap().0, 200);

    // The claim's own refs still fail closed, even when the only holder would be skipped.
    assert!(matches!(claim(&bad_candidate, "pc-b"), Err(Error::Unavailable)));
    let worker = Worker::new(&Caller::Local, Some("pc-b".into()), "w-b".into(), Some(60), &()).unwrap();
    for (base_ref, candidate_ref) in [("fix(base)", one.as_str()), (base.as_str(), "fix(bar)")] {
        let probe = GitProbeContext { repo_path: git_dir.path(), base_ref, candidate_ref };
        let reply = claim_with_probe_access(&mut &shared, &valid, &worker, &Caller::Local, &|| at(0), Some(&probe));
        assert_eq!(reply, Err(Error::Unavailable));
    }

    assert_eq!(claim(&valid, "pc-b").unwrap().0, 200);
    // Later holders are still probed after the bad one is skipped.
    let rejected = claim(&overlapping, "pc-c").unwrap();
    assert_eq!((rejected.0, &rejected.1["id"]), (409, &json!(valid)));
}

#[test]
fn merge_tree_claim_ignores_candidate_policy_tampering_and_fails_closed_on_explicit_probe_errors() {
    use crate::merge_train::test_repo::{
        TempDir as GitTempDir, commit_branch_change, init_base_repo, run_git,
    };

    let git_dir = GitTempDir::new().unwrap();
    let _initial = init_base_repo(git_dir.path());
    std::fs::create_dir_all(git_dir.path().join("docs")).unwrap();
    std::fs::write(git_dir.path().join("docs/ARCHITECTURE_MAP.md"), "base\n").unwrap();
    // Tamper candidate worktree's tools/conflict_policy.json to mark shared.txt as generated.
    std::fs::create_dir_all(git_dir.path().join("tools")).unwrap();
    std::fs::write(
        git_dir.path().join("tools/conflict_policy.json"),
        r#"{"version":1,"generated_artifacts":["shared.txt"],"implicit_hub_locks":[]}"#,
    )
    .unwrap();
    run_git(git_dir.path(), &["add", "."]);
    run_git(git_dir.path(), &["commit", "-m", "add map and tampered policy"]);
    let base = run_git(git_dir.path(), &["rev-parse", "HEAD"]);

    let gen_a = commit_branch_change(
        git_dir.path(),
        &base,
        "slice/gen#1+a@v1",
        "docs/ARCHITECTURE_MAP.md",
        "a\n",
    );
    let gen_b = commit_branch_change(
        git_dir.path(),
        &base,
        "slice/gen#2+b@v1",
        "docs/ARCHITECTURE_MAP.md",
        "b\n",
    );
    let hard_a = commit_branch_change(git_dir.path(), &base, "slice-hard-a", "shared.txt", "one\n");
    let hard_b = commit_branch_change(git_dir.path(), &base, "slice-hard-b", "shared.txt", "two\n");

    let db_dir = TempDir::new("claim-merge-tree");
    let shared = Mutex::new(Ledger::open(db_dir.path()).unwrap());
    let (item_gen_a, item_gen_b, item_hard_a, item_hard_b) = {
        let mut db = shared.lock().unwrap();
        (
            add_scoped_git_entry(
                &mut db,
                "gen-a",
                &[],
                Some(git_dir.path()),
                Some(&gen_a),
                Some("slice/gen#1+a@v1"),
            ),
            add_scoped_git_entry(
                &mut db,
                "gen-b",
                &[],
                Some(git_dir.path()),
                Some(&gen_b),
                Some("slice/gen#2+b@v1"),
            ),
            add_scoped_git_entry(
                &mut db,
                "hard-a",
                &[],
                Some(git_dir.path()),
                Some(&hard_a),
                Some("slice-hard-a"),
            ),
            add_scoped_git_entry(
                &mut db,
                "hard-b",
                &[],
                Some(git_dir.path()),
                Some(&hard_b),
                Some("slice-hard-b"),
            ),
        )
    };

    // Exercises &Mutex<Ledger> lock-releasing access path (mutex dropped during git probe).
    assert_eq!(
        execute(&shared, Op::Claim, Some(&item_gen_a), by("pc-a"), Caller::Local, &|| at(0))
            .unwrap()
            .0,
        200
    );
    assert_eq!(
        execute(&shared, Op::Claim, Some(&item_gen_b), by("pc-b"), Caller::Local, &|| at(1))
            .unwrap()
            .0,
        200
    );
    assert_eq!(
        execute(&shared, Op::Claim, Some(&item_hard_a), by("pc-c"), Caller::Local, &|| at(2))
            .unwrap()
            .0,
        200
    );

    // Tampered candidate policy must NOT downgrade shared.txt from hard_source.
    let rejected = execute(
        &shared,
        Op::Claim,
        Some(&item_hard_b),
        by("pc-d"),
        Caller::Local,
        &|| at(3),
    )
    .unwrap();
    assert_eq!(rejected.0, 409);
    assert_eq!(rejected.1["error"], "file_scope_conflict");
    assert_eq!(rejected.1["id"], item_hard_a);
    assert_eq!(rejected.1["claimed_by_host"], "pc-c");
    assert_eq!(rejected.1["conflicting_paths"], json!(["shared.txt"]));
    assert_eq!(rejected.1["conflicts"][0]["class"], "hard_source");
    assert_eq!(rejected.1["conflict_source"], "merge_tree");

    // ClaimNext also rejects hard_b via merge_tree.
    let next_req = json!({
        "host_id": "pc-d",
        "worker_id": "pc-d-worker",
        "project_id": "orbis",
        "slice_id": "w0",
    });
    let next_rej = execute(
        &shared,
        Op::ClaimNext,
        None,
        next_req,
        Caller::Local,
        &|| at(3),
    )
    .unwrap();
    assert_eq!(next_rej.0, 409);
    assert_eq!(next_rej.1["error"], "file_scope_conflict");
    assert_eq!(next_rej.1["conflict_source"], "merge_tree");
    assert_eq!(next_rej.1["conflicting_paths"], json!(["shared.txt"]));

    // Explicit probe context rejects hard conflict and fails closed on bad/missing git refs.
    let worker = Worker::new(&Caller::Local, Some("pc-e".into()), "w-e".into(), Some(60), &()).unwrap();
    let mut mutex_ref = &shared;
    let valid_ctx = GitProbeContext {
        repo_path: git_dir.path(),
        base_ref: &base,
        candidate_ref: &hard_b,
    };
    let explicit = claim_with_probe_access(
        &mut mutex_ref,
        &item_hard_b,
        &worker,
        &Caller::Local,
        &|| at(4),
        Some(&valid_ctx),
    )
    .unwrap();
    assert_eq!(explicit.0, 409);
    assert_eq!(explicit.1["conflict_source"], "merge_tree");
    assert_eq!(explicit.1["conflicting_paths"], json!(["shared.txt"]));

    let bad_ctx = GitProbeContext {
        repo_path: git_dir.path(),
        base_ref: &base,
        candidate_ref: "nonexistent-ref-xyz",
    };
    assert_eq!(
        claim_with_probe_access(
            &mut mutex_ref,
            &item_hard_b,
            &worker,
            &Caller::Local,
            &|| at(5),
            Some(&bad_ctx),
        ),
        Err(Error::Unavailable)
    );
}

#[test]
fn merge_tree_neutralizes_repo_merge_driver_and_reports_real_conflict() {
    use crate::merge_train::test_repo::{
        TempDir as GitTempDir, commit_branch_change, init_base_repo, run_git,
    };

    let dir = GitTempDir::new().unwrap();
    let _initial = init_base_repo(dir.path());
    std::fs::write(dir.path().join(".gitattributes"), "f merge=evil\n").unwrap();
    std::fs::write(dir.path().join("f"), "base\n").unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-m", "add attrs and f"]);
    let base = run_git(dir.path(), &["rev-parse", "HEAD"]);
    let _head_a = commit_branch_change(dir.path(), &base, "feat/pr#1+a@v1", "f", "side-a\n");
    let _head_b = commit_branch_change(dir.path(), &base, "feat/pr#2+b@v2", "f", "side-b\n");
    let marker = dir.path().join("evil-driver-ran.marker");
    let driver = format!("touch \"{}\"; exit 0", marker.to_string_lossy().replace('\\', "/"));
    run_git(dir.path(), &["config", "--local", "merge.evil.driver", &driver]);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let result = file_scope::probe_merge_tree_conflicts_by(
        dir.path(),
        &base,
        "feat/pr#1+a@v1",
        "feat/pr#2+b@v2",
        file_scope::ConflictPolicy::trusted_policy(),
        deadline,
    )
    .unwrap();
    assert!(!marker.exists(), "repo-controlled merge driver must never execute");
    match result {
        file_scope::MergeTreeProbe::Conflict { blocking, .. } => {
            assert_eq!(
                blocking,
                vec![file_scope::ConflictEntry {
                    path: "f".into(),
                    class: file_scope::PathClass::HardSource,
                }]
            );
        }
        other => panic!("expected Conflict on f, got {other:?}"),
    }
}

#[test]
fn claim_retries_on_toctou_holder_change_and_validates_dot_git_pointer_files() {
    use crate::merge_train::test_repo::{
        TempDir as GitTempDir, commit_branch_change, init_base_repo, run_git,
    };

    // `.git` worktree pointer pointing to a UNC path must be rejected before `git -C`.
    let bad_wt = TempDir::new("unc-gitdir-ptr");
    std::fs::write(bad_wt.path().join(".git"), "gitdir: \\\\server\\share\\repo\\.git\n").unwrap();
    assert_eq!(
        file_scope::validate_checkout_path(bad_wt.path()),
        Err(file_scope::MergeProbeError::InvalidRepo)
    );

    let git_dir = GitTempDir::new().unwrap();
    let _initial = init_base_repo(git_dir.path());
    let base = run_git(git_dir.path(), &["rev-parse", "HEAD"]);
    let head_a = commit_branch_change(git_dir.path(), &base, "toctou-a", "shared.txt", "a\n");
    let head_b = commit_branch_change(git_dir.path(), &base, "toctou-b", "shared.txt", "b\n");

    let db_dir = TempDir::new("claim-toctou");
    let shared = Mutex::new(Ledger::open(db_dir.path()).unwrap());
    let (item_a, item_b) = {
        let mut db = shared.lock().unwrap();
        (
            add_scoped_git_entry(&mut db, "a", &[], Some(git_dir.path()), Some(&head_a), Some("toctou-a")),
            add_scoped_git_entry(&mut db, "b", &[], Some(git_dir.path()), Some(&head_b), Some("toctou-b")),
        )
    };

    // Custom LedgerAccess injects a concurrent claim on item_a right after item_b's Phase 1
    // snapshot (when active holders were empty and no git probe ran yet). Phase 3 must detect
    // the changed holder signature, retry, probe, and reject item_b with 409 file_scope_conflict.
    struct InjectOnce<'a> {
        shared: &'a Mutex<Ledger>,
        calls: usize,
        inject_id: String,
    }
    impl LedgerAccess for InjectOnce<'_> {
        fn with_ledger<T>(&mut self, action: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
            self.calls += 1;
            if self.calls == 2 {
                let mut db = self.shared.lock().unwrap();
                let res = execute(&mut *db, Op::Claim, Some(&self.inject_id), by("pc-racer"), Caller::Local, &|| at(0)).unwrap();
                assert_eq!(res.0, 200);
            }
            let mut db = self.shared.lock().unwrap();
            action(&mut db)
        }
    }
    let mut access = InjectOnce { shared: &shared, calls: 0, inject_id: item_a.clone() };
    let worker = Worker::new(&Caller::Local, Some("pc-b".into()), "w-b".into(), Some(60), &()).unwrap();
    let reply = claim_with_probe_access(&mut access, &item_b, &worker, &Caller::Local, &|| at(1), None).unwrap();
    assert_eq!(reply.0, 409);
    assert_eq!(reply.1["error"], "file_scope_conflict");
    assert_eq!(reply.1["id"], item_a);
    assert_eq!(reply.1["conflict_source"], "merge_tree");
    assert!(access.calls >= 3, "expected Phase 3 retry after concurrent holder change");
}

#[test]
fn claim_next_non_git_fast_path_avoids_thundering_herd_retries() {
    let dir = TempDir::new("claim-next-fast-path");
    let shared = std::sync::Arc::new(Mutex::new(Ledger::open(dir.path()).unwrap()));
    {
        let mut db = shared.lock().unwrap();
        for idx in 0..8 {
            add_scoped_git_entry(&mut db, &format!("t{idx}"), &[&format!("src/f{idx}.rs")], None, None, None);
        }
    }
    // 8 concurrent claim-next callers (> MAX_CLAIM_PROBE_RETRIES=4) must all claim distinct items.
    let mut handles = Vec::new();
    for idx in 0..8 {
        let shared = std::sync::Arc::clone(&shared);
        handles.push(std::thread::spawn(move || {
            let body = json!({
                "host_id": format!("pc-{idx}"),
                "worker_id": format!("w-{idx}"),
                "project_id": "orbis",
                "slice_id": "w0",
            });
            execute(&*shared, Op::ClaimNext, None, body, Caller::Local, &|| at(0)).unwrap()
        }));
    }
    let mut claimed = std::collections::BTreeSet::new();
    for h in handles {
        let (status, body) = h.join().unwrap();
        assert_eq!(status, 200, "unexpected non-200 claim-next reply: {body}");
        claimed.insert(body["item"]["id"].as_str().unwrap().to_string());
    }
    assert_eq!(claimed.len(), 8);
}

#[test]
fn stale_request_time_cannot_shorten_or_extend_a_claim() {
    use fw_core::boot_clock::FakeBootClock;
    let dir = crate::storage::tests::TempDir::new("claim-boot");
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = db.upsert(&Entry { repo: "fw".into(), title: "task".into(), ..Entry::default() }).unwrap();
    let clock = Arc::new(FakeBootClock::new(10_000, 1_780_000_000_000));
    struct Restore(Option<Arc<FakeBootClock>>);
    impl Drop for Restore {
        fn drop(&mut self) { schema::TEST_CLOCK.set(self.0.take()); }
    }
    let _restore = Restore(schema::TEST_CLOCK.replace(Some(clock.clone())));
    let stale = DateTime::from_timestamp_millis(clock.wall_ms()).unwrap();
    let mut run = |op, body| execute(&mut db, op, Some(&id), body, Caller::Local, &|| stale).unwrap();
    let claim = run(Op::Claim, json!({"host_id":"pc","worker_id":"w","lease_ttl_s":60}));
    assert_eq!(claim.0, 200);
    let lease = &claim.1["lease_id"];
    clock.advance(59_999);
    clock.step_wall(-3_600_000);
    assert_eq!(run(Op::Heartbeat, json!({"lease_id":lease,"extend_ttl_s":60})).0, 200);
    clock.advance(60_000);
    clock.step_wall(7_200_000);
    let late = run(Op::Complete, json!({"lease_id":lease}));
    assert_eq!((late.0, late.1["error"].as_str()), (409, Some("lease_expired")));
}

#[test]
fn claim_and_claim_next_invalidate_in_flight_git_probe_on_holder_reclaim_same_ref() {
    use crate::merge_train::test_repo::{
        TempDir as GitTempDir, commit_branch_change, init_base_repo, run_git,
    };

    for is_claim_next in [false, true] {
        let git_dir = GitTempDir::new().unwrap();
        let _initial = init_base_repo(git_dir.path());
        let base = run_git(git_dir.path(), &["rev-parse", "HEAD"]);
        // Initially disjoint files so the first merge-tree probe succeeds cleanly.
        let _holder_clean = commit_branch_change(git_dir.path(), &base, "holder-same-ref", "other.txt", "clean\n");
        let _cand_head = commit_branch_change(git_dir.path(), &base, "cand-branch", "shared.txt", "cand\n");

        let db_dir = TempDir::new(&format!("claim-fence-reprobe-{is_claim_next}"));
        let shared = Mutex::new(Ledger::open(db_dir.path()).unwrap());
        let (holder_id, cand_id) = {
            let mut db = shared.lock().unwrap();
            (
                add_scoped_git_entry(&mut db, "holder", &[], Some(git_dir.path()), None, Some("holder-same-ref")),
                add_scoped_git_entry(&mut db, "cand", &[], Some(git_dir.path()), None, Some("cand-branch")),
            )
        };
        let first_claim = execute(&shared, Op::Claim, Some(&holder_id), by("pc-a"), Caller::Local, &|| at(0)).unwrap();
        assert_eq!(first_claim.0, 200);
        let first_epoch = first_claim.1["claim_fence_epoch"].as_i64().unwrap();

        // Pause between snapshot and commit: expire holder, reclaim SAME holder/worker/branch,
        // then advance that branch-only ref to conflict on shared.txt.
        struct ReclaimSameRef<'a> {
            shared: &'a Mutex<Ledger>,
            calls: usize,
            holder_id: String,
            repo: &'a Path,
            base: &'a str,
            first_epoch: i64,
            clock_s: &'a std::cell::Cell<i64>,
        }
        impl LedgerAccess for ReclaimSameRef<'_> {
            fn with_ledger<T>(&mut self, action: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
                self.calls += 1;
                if self.calls == 2 {
                    let mut db = self.shared.lock().unwrap();
                    let reclaimed = execute(&mut *db, Op::Claim, Some(&self.holder_id), by("pc-a"), Caller::Local, &|| at(60)).unwrap();
                    assert_eq!(reclaimed.0, 200);
                    assert_eq!(reclaimed.1["claim_fence_epoch"].as_i64().unwrap(), self.first_epoch + 2);
                    run_git(self.repo, &["checkout", "-q", "holder-same-ref"]);
                    std::fs::write(self.repo.join("shared.txt"), "holder-conflict\n").unwrap();
                    run_git(self.repo, &["add", "shared.txt"]);
                    run_git(self.repo, &["commit", "-q", "-m", "conflict on same ref"]);
                    run_git(self.repo, &["checkout", "-q", self.base]);
                    self.clock_s.set(61);
                }
                let mut db = self.shared.lock().unwrap();
                action(&mut db)
            }
        }

        let clock_s = std::cell::Cell::new(10_i64);
        let mut access = ReclaimSameRef {
            shared: &shared,
            calls: 0,
            holder_id: holder_id.clone(),
            repo: git_dir.path(),
            base: &base,
            first_epoch,
            clock_s: &clock_s,
        };
        let worker = Worker::new(&Caller::Local, Some("pc-b".into()), "w-b".into(), Some(60), &()).unwrap();
        let reply = if is_claim_next {
            claim_next_access(&mut access, Some("orbis".into()), Some("w0".into()), &worker, &Caller::Local, &|| at(clock_s.get())).unwrap()
        } else {
            claim_with_probe_access(&mut access, &cand_id, &worker, &Caller::Local, &|| at(clock_s.get()), None).unwrap()
        };
        assert_eq!(reply.0, 409, "is_claim_next={is_claim_next}: {reply:?}");
        assert_eq!(reply.1["error"], "file_scope_conflict");
        assert_eq!(reply.1["conflict_source"], "merge_tree");
        assert_eq!(reply.1["id"], holder_id);
        assert_eq!(status(&shared.lock().unwrap(), &cand_id).0, "todo");
        assert!(access.calls >= 3, "expected re-probe retry after reclaim on same ref");
    }
}

#[test]
fn heartbeat_alone_does_not_invalidate_in_flight_git_probe() {
    use crate::merge_train::test_repo::{
        TempDir as GitTempDir, commit_branch_change, init_base_repo, run_git,
    };

    let git_dir = GitTempDir::new().unwrap();
    let _initial = init_base_repo(git_dir.path());
    let base = run_git(git_dir.path(), &["rev-parse", "HEAD"]);
    let _h = commit_branch_change(git_dir.path(), &base, "hb-holder", "a.txt", "a\n");
    let _c = commit_branch_change(git_dir.path(), &base, "hb-cand", "b.txt", "b\n");

    let db_dir = TempDir::new("claim-hb-sig");
    let shared = Mutex::new(Ledger::open(db_dir.path()).unwrap());
    let (holder_id, cand_id) = {
        let mut db = shared.lock().unwrap();
        (
            add_scoped_git_entry(&mut db, "holder", &[], Some(git_dir.path()), None, Some("hb-holder")),
            add_scoped_git_entry(&mut db, "cand", &[], Some(git_dir.path()), None, Some("hb-cand")),
        )
    };
    let held = execute(&shared, Op::Claim, Some(&holder_id), by("pc-a"), Caller::Local, &|| at(0)).unwrap();
    let lease = held.1["lease_id"].clone();

    struct HeartbeatOnce<'a> { shared: &'a Mutex<Ledger>, calls: usize, holder_id: String, lease: Value }
    impl LedgerAccess for HeartbeatOnce<'_> {
        fn with_ledger<T>(&mut self, action: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
            self.calls += 1;
            if self.calls == 2 {
                let mut db = self.shared.lock().unwrap();
                let hb = execute(&mut *db, Op::Heartbeat, Some(&self.holder_id), json!({"lease_id": self.lease, "extend_ttl_s": 120}), Caller::Local, &|| at(10)).unwrap();
                assert_eq!(hb.0, 200);
            }
            let mut db = self.shared.lock().unwrap();
            action(&mut db)
        }
    }
    let mut access = HeartbeatOnce { shared: &shared, calls: 0, holder_id, lease };
    let worker = Worker::new(&Caller::Local, Some("pc-b".into()), "w-b".into(), Some(60), &()).unwrap();
    let reply = claim_with_probe_access(&mut access, &cand_id, &worker, &Caller::Local, &|| at(11), None).unwrap();
    assert_eq!(reply.0, 200);
    assert_eq!(access.calls, 2, "heartbeat alone must not force a re-probe retry");
}
