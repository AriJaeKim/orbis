use super::*;

#[test]
fn reaper_breaks_deadline_ties_and_fences_the_next_claim() {
    let dir = TempDir::new("orphan-fence");
    let mut db = Ledger::open(dir.path()).unwrap();
    let ids = ["first", "second", "third"].map(|title| {
        let id = add(&mut db, "fw", title, None, &[title]);
        assert_eq!(run(&mut db, Op::Claim, Some(&id), by("old"), 0).0, 200);
        id
    });
    let [id, second, third] = &ids;
    db.0.execute(
        "UPDATE backlog_items SET claim_expires_at=1 WHERE id=?",
        [third],
    )
    .unwrap();
    assert_eq!(db.reap_orphans(0).unwrap(), 0);
    assert_eq!(db.reap_orphans(2).unwrap(), 2);
    for reaped in [third, id] {
        assert_eq!(status(&db, reaped), ("todo".into(), None));
        assert_eq!(fencing::fence_epoch(&db.0, reaped).unwrap(), 2);
        assert_eq!(
            kinds(&db, reaped),
            ["upsert", "lease_claimed", "lease_expired"]
        );
    }
    assert_eq!(status(&db, second).0, "in_progress");
    assert_eq!(db.reap_orphans(usize::MAX).unwrap(), 1);
    assert_eq!(db.reap_orphans(1).unwrap(), 0);

    let replies = race(&dir, 4, Op::Claim, Some(id), json!({}));
    assert_one_winner(&replies);
    let won = &replies.iter().find(|reply| reply.0 == 200).unwrap().1;
    assert_eq!(won["claim_fence_epoch"], 3);
    let stale = json!({"lease_id": won["lease_id"], "claim_fence_epoch": 1});
    for op in [Op::Heartbeat, Op::Release, Op::Complete] {
        let reply = execute(
            &mut db,
            op,
            Some(id),
            stale.clone(),
            Caller::Local,
            &Utc::now,
        )
        .unwrap();
        assert_eq!(
            (reply.0, reply.1["error"].as_str()),
            (409, Some("stale_fencing_token"))
        );
    }
    let close = |epoch| {
        serde_json::from_value(json!({
            "status":"done","claim_fence_epoch":epoch,
            "receipt":{"kind":"merged_pr","at":Utc::now(),"reference":"fw#41","note":"merged"}
        }))
        .unwrap()
    };
    assert!(matches!(
        db.close(id, close(1)),
        Err(Error::StaleFencingToken)
    ));
    assert_eq!(status(&db, id).0, "in_progress");
    db.close(id, close(3)).unwrap();
    assert_eq!(status(&db, id), ("done".into(), None));
}

#[test]
fn failed_audit_rolls_back_claim_renewal_release_expiry_and_receipt() {
    let dir = TempDir::new("lease-rollback");
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = add(&mut db, "fw", "atomic", None, &[]);
    let fail_events = |db: &Ledger| {
        db.0.execute_batch(
            "CREATE TRIGGER fail_event BEFORE INSERT ON backlog_events
         BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;",
        )
        .unwrap()
    };
    fail_events(&db);
    assert!(
        execute(
            &mut db,
            Op::Claim,
            Some(&id),
            by("host"),
            Caller::Local,
            &|| at(0)
        )
        .is_err()
    );
    assert_eq!(status(&db, &id), ("todo".into(), None));
    assert_eq!(fencing::fence_epoch(&db.0, &id).unwrap(), 0);
    db.0.execute_batch("DROP TRIGGER fail_event").unwrap();
    let lease = run(&mut db, Op::Claim, Some(&id), by("host"), 0).1["lease_id"].clone();
    fail_events(&db);
    for op in [Op::Heartbeat, Op::Release, Op::Complete] {
        let body = json!({"lease_id":lease,"claim_fence_epoch":1});
        assert!(execute(&mut db, op, Some(&id), body, Caller::Local, &|| at(55)).is_err());
    }
    assert!(db.reap_orphans(1).is_err());
    drop(db);
    let mut db = Ledger::open(dir.path()).unwrap();
    assert!(db.0.prepare(
        "SELECT 1 FROM backlog_items WHERE status='in_progress' AND terminal_receipt_json IS NULL
         AND claim_lease_id=? AND claim_expires_at=? AND claim_fence_epoch=1"
    ).unwrap().exists(params![lease.as_str().unwrap(), at(60).timestamp_millis()]).unwrap());
    assert_eq!(kinds(&db, &id), ["upsert", "lease_claimed"]);
    db.0.execute_batch("DROP TRIGGER fail_event").unwrap();
    let body = json!({"lease_id":lease,"claim_fence_epoch":1});
    assert_eq!(run(&mut db, Op::Complete, Some(&id), body, 56).0, 200);
    assert_eq!(status(&db, &id), ("done".into(), None));
    assert_eq!(kinds(&db, &id).last().unwrap(), "lease_completed");
}

#[test]
fn additive_upgrade_keeps_terminal_receipt_active_lease_and_history() {
    let dir = TempDir::new("pre-epoch-ledger");
    let mut db = Ledger::open(dir.path()).unwrap();
    let done = add(&mut db, "fw", "finished", None, &[]);
    let held = add(&mut db, "fw", "active", None, &[]);
    for id in [&done, &held] {
        let reply = run(&mut db, Op::Claim, Some(id), by("host"), 0);
        assert_eq!(reply.0, 200);
        if id == &done {
            let body = json!({"lease_id":reply.1["lease_id"]});
            assert_eq!(run(&mut db, Op::Complete, Some(id), body, 1).0, 200);
        }
    }
    let rows = |db: &Ledger| {
        db.0.prepare(
            "SELECT json_array(seq,id,title,status,claim_lease_id,claim_expires_at,
         terminal_receipt_json,identity_hash) FROM backlog_items ORDER BY seq",
        )
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    };
    let before = rows(&db);
    db.0.execute_batch("ALTER TABLE backlog_items DROP COLUMN claim_fence_epoch")
        .unwrap();
    drop(db);
    for _ in 0..2 {
        let db = Ledger::open(dir.path()).unwrap();
        assert_eq!(rows(&db), before);
        assert_eq!(
            kinds(&db, &done),
            ["upsert", "lease_claimed", "lease_completed"]
        );
        assert_eq!(kinds(&db, &held), ["upsert", "lease_claimed"]);
        assert_eq!(fencing::fence_epoch(&db.0, &held).unwrap(), 0);
    }
}

#[test]
fn expiry_beyond_the_batch_cannot_be_renewed_or_completed() {
    let dir = TempDir::new("expiry-batch");
    let mut db = Ledger::open(dir.path()).unwrap();
    let mut last = String::new();
    for seq in 0..REAP_BATCH + 2 {
        last = add(&mut db, "fw", &format!("item-{seq}"), None, &[]);
    }
    db.0.execute_batch(
        "UPDATE backlog_items SET status='in_progress',claim_lease_id=id,
         claim_owner_host='pc',claim_worker_id='worker',claim_expires_at=1,claim_fence_epoch=1",
    )
    .unwrap();
    let request = json!({"lease_id":last,"claim_fence_epoch":1});
    let reply = run(&mut db, Op::Heartbeat, Some(&last), request.clone(), 1);
    assert_eq!(reply.1["error"], "stale_fencing_token");
    assert_eq!(reply.1["claim_fence_epoch"], 2);
    assert_eq!(db.reap_orphans(usize::MAX).unwrap(), 1);
    assert_eq!(run(&mut db, Op::Complete, Some(&last), request, 2).0, 409);
    assert_eq!(status(&db, &last), ("todo".into(), None));
}

#[test]
fn close_requires_the_replacement_claim_epoch_even_for_null_or_omitted_tokens() {
    let dir = TempDir::new("fenced-close");
    let store = crate::feature_requests::FeatureRequestStore::new(dir.path());
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = add(&mut db, "fw", "replacement", None, &[]);
    assert_eq!(run(&mut db, Op::Claim, Some(&id), by("old"), 0).0, 200);
    let (_, grant) = execute(&mut db, Op::Claim, Some(&id), by("new"), Caller::Local, &Utc::now).unwrap();
    assert_eq!(grant["claim_fence_epoch"], 3);
    for epoch in [None, Some(Value::Null), Some(json!(1)), Some(json!(3))] {
        let mut body = json!({"status":"done",
            "receipt":{"kind":"merged_pr","at":Utc::now(),"reference":"fw#42","note":"merged"}});
        if let Some(token) = epoch {
            body["claim_fence_epoch"] = token;
        }
        let raw = format!("POST /v1/backlog/{id}/close HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}", body.to_string().len());
        let reply = respond(&crate::http::parse(raw.as_bytes()).unwrap(), Some(&store));
        if body["claim_fence_epoch"] == 3 {
            assert_eq!(reply.status, 200);
            assert_eq!(status(&db, &id), ("done".into(), None));
        } else {
            assert_eq!(reply.status, 409);
            assert_eq!(serde_json::from_slice::<Value>(&reply.body).unwrap()["error"], "stale_fencing_token");
            assert_eq!(status(&db, &id), ("in_progress".into(), Some("new".into())));
        }
    }
}

#[test]
fn direct_claim_reaps_target_beyond_batch_and_ignores_expired_scope_holders() {
    let dir = TempDir::new("direct-expiry");
    let mut db = Ledger::open(dir.path()).unwrap();
    for seq in 0..REAP_BATCH {
        add(&mut db, "fw", &format!("item-{seq}"), None, &[]);
    }
    add(&mut db, "fw", "stale blocker", None, &["src/shared.rs"]);
    let target = add(&mut db, "fw", "target", None, &["src/shared.rs"]);
    db.0.execute_batch(
        "UPDATE backlog_items SET status='in_progress',claim_lease_id=id,
         claim_owner_host='pc',claim_worker_id='worker',claim_expires_at=1,claim_fence_epoch=1",
    ).unwrap();
    let (code, grant) = run(&mut db, Op::Claim, Some(&target), by("replacement"), 1);
    assert_eq!(code, 200, "{grant}");
    assert_eq!(grant["claim_fence_epoch"], 3);
    assert_eq!(kinds(&db, &target), ["upsert", "lease_expired", "lease_claimed"]);
}
