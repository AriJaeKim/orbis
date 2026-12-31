use super::*;
use crate::storage::tests::TempDir;
use serde_json::{Value, json};

fn submit(db: &mut Ledger, body: Value) -> Result<(u16, Value)> {
    db.propose(serde_json::from_value(body).unwrap())
}

impl Ledger {
    pub(crate) fn seed_review_proposal(&mut self) -> String {
        let (code, created) = submit(self, json!({"title":"Review","source":"manual","priority":"P0"})).unwrap();
        assert_eq!(code, 201);
        created["item"]["id"].as_str().unwrap().to_owned()
    }
}

#[test]
fn project_backlog_counts_only_include_reviewed_proposals() {
    let dir = TempDir::new("project-backlog-intake");
    let mut db = Ledger::open(dir.path()).unwrap();
    let id = db.seed_review_proposal();
    let rows = || Ledger::active_rows_readonly(dir.path(), 100).unwrap();
    assert!(rows().is_empty());
    db.promote(&id, Default::default()).unwrap();
    let active = rows();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, id);
}

#[test]
fn key_covers_review_open_blocked_and_completed_work() {
    let dir = TempDir::new("intake-key");
    let mut db = Ledger::open(dir.path()).unwrap();
    let proposal = json!({"title":"First","source":"triage","dedupe_key":"  Key   A "});
    let (code, created) = submit(&mut db, proposal).unwrap();
    assert_eq!(code, 201);
    assert_eq!(created["item"]["dedupe_key"], "key a");
    for status in ["proposed", "todo", "blocked", "done"] {
        match status {
            "todo" => {
                db.promote("BL-0001", Default::default()).unwrap();
            }
            "blocked" => {
                db.0.execute("UPDATE backlog_items SET status='blocked'", [])
                    .unwrap();
            }
            "done" => db
                .close(
                    "BL-0001",
                    Close {
                        claim_fence_epoch: None,
                        status: "done".into(),
                        receipt: TerminalReceipt {
                            kind: "merged_pr".into(),
                            reference: "pr/1".into(),
                            note: "merged".into(),
                            at: Utc::now(),
                        },
                    },
                )
                .unwrap(),
            _ => {}
        }
        let (code, result) = submit(
            &mut db,
            json!({"title":"Another","source":"manual","dedupe_key":"KEY a"}),
        )
        .unwrap();
        assert_eq!(code, 200);
        assert_eq!(result["deduped"], true);
        assert_eq!(result["existing_id"], "BL-0001");
        assert_eq!(result["existing_status"], status);
    }
    assert!(matches!(
        db.promote("BL-0001", Default::default()),
        Err(Error::Conflict)
    ));
    assert_eq!(
        db.0.query_row("SELECT count(*) FROM backlog_items", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn normalized_title_matches_legacy_rows_only_in_same_project() {
    let dir = TempDir::new("intake-title");
    let mut db = Ledger::open(dir.path()).unwrap();
    db.upsert(&Entry {
        repo: "Org/Repo.git".into(),
        title: "Check  queue".into(),
        ..Default::default()
    })
    .unwrap();
    let mut p = json!({"title":" check\tQUEUE ","project":"org/repo","source":"polymath"});
    assert_eq!(
        submit(&mut db, p.clone()).unwrap().1["existing_id"],
        "BL-0001"
    );
    p["project"] = json!("other");
    let item = submit(&mut db, p.clone()).unwrap().1;
    assert_eq!(item["item"]["id"], "BL-0002");
    assert!(item["item"]["dedupe_key"].is_string());
    p["dedupe_key"] = json!("different");
    assert_eq!(submit(&mut db, p).unwrap().1["existing_id"], "BL-0002");
    for bad in [
        json!({"title":" ","source":"manual"}),
        json!({"title":"a","source":"manual","dedupe_key":"a".repeat(257)}),
        json!({"title":"a","source":"manual","priority":"P4"}),
        json!({"title":"a".repeat(MAX_TITLE_BYTES+1),"source":"manual"}),
    ] {
        assert_eq!(submit(&mut db, bad), Err(Error::Invalid));
    }
}

#[test]
fn refill_cannot_reserve_a_proposal() {
    let dir = TempDir::new("intake-refill");
    let mut db = Ledger::open(dir.path()).unwrap();
    let (_, created) = submit(&mut db, json!({"title":"Investigate","source":"manual"})).unwrap();
    // Exercise the eligibility predicate independently of checkout availability.
    let conflicts = |db: &mut Ledger| {
        db.write(|tx| distributed_claims::refill_conflict(tx, "BL-0001", Utc::now()))
            .unwrap()
    };
    assert!(conflicts(&mut db));
    let svc = crate::runner::SessionService::without_runner(
        crate::threads::ThreadStore::open(dir.path()).unwrap(),
    );
    let revision = created["item"]["updated_at"].as_str().unwrap();
    let outcome = db
        .refill(
            &mut crate::worktrees::RefillChecks::unverified(),
            "BL-0001",
            |_| Ok(()),
            &svc,
            "codex",
            ("gpt-6.3-astra", None),
            revision,
        )
        .unwrap();
    assert_eq!(outcome, "conflict");
    assert!(
        !db.0
            .prepare("SELECT 1 FROM refill_claims")
            .unwrap()
            .exists([])
            .unwrap()
    );
    assert!(
        db.0.prepare("SELECT 1 FROM backlog_items WHERE status='proposed'")
            .unwrap()
            .exists([])
            .unwrap()
    );
    db.promote("BL-0001", Default::default()).unwrap();
    assert!(!conflicts(&mut db));
}

#[test]
fn upgrade_preserves_claim_identity_and_events_across_reopens() {
    let dir = TempDir::new("intake-upgrade");
    let conn = Connection::open(validate_ledger_dir(dir.path()).unwrap()).unwrap();
    let old = schema::SCHEMA
        .replace("'proposed',", "")
        .lines()
        .filter(|s| !s.contains("dedupe_key") && !s.contains("CHECK (status!="))
        .collect::<Vec<_>>()
        .join("\n");
    conn.execute_batch(&old).unwrap();
    fencing::migrate_claims(&conn).unwrap();
    conn.execute_batch("INSERT INTO backlog_items(repo,title,priority,status,source,created_at,updated_at,
        claim_owner_host,claim_worker_id,claim_lease_id,claim_expires_at,claim_fence_epoch,identity_hash)
        VALUES('repo','renamed','P1','in_progress','composer_backlog','x','x','pc','w','lease',99,7,'original');
        INSERT INTO backlog_events(item_id,at,event_kind,detail_json) VALUES('BL-0001','x','upsert','{}');").unwrap();
    drop(conn);
    for _ in 0..2 {
        let mut db = Ledger::open(dir.path()).unwrap();
        assert!(
            db.0.prepare(
                "SELECT 1 FROM backlog_items JOIN backlog_events ON item_id=id
            WHERE claim_fence_epoch=7 AND claim_lease_id='lease' AND identity_hash='original'
            AND source='composer_backlog' AND dedupe_key IS NULL"
            )
            .unwrap()
            .exists([])
            .unwrap()
        );
        assert!(
            db.0.execute("UPDATE backlog_items SET identity_hash='changed'", [])
                .is_err()
        );
        assert!(
            !db.0
                .prepare("PRAGMA foreign_key_check")
                .unwrap()
                .exists([])
                .unwrap()
        );
        assert_eq!(
            submit(&mut db, json!({"title":"new","source":"manual"}))
                .unwrap()
                .1["item"]["id"],
            "BL-0002"
        );
    }
}

#[test]
fn concurrent_same_key_inserts_once() {
    let dir = TempDir::new("intake-race");
    let db = Ledger::open(dir.path()).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let mut results = std::thread::scope(|scope| {
        let handles = ["First", "Second"].map(|title| {
            let mut writer = Ledger::open(dir.path()).unwrap();
            let start = &barrier;
            scope.spawn(move || {
                start.wait();
                submit(
                    &mut writer,
                    json!({"title":title,"source":"manual","dedupe_key":"shared"}),
                )
                .unwrap()
            })
        });
        handles.map(|h| h.join().unwrap())
    });
    results.sort_by_key(|(code, _)| *code);
    let [(duplicate, existing), (created, new)] = results;
    assert_eq!((duplicate, created), (200, 201));
    assert_eq!(existing["deduped"], true);
    assert_eq!(new["deduped"], false);
    assert_eq!(existing["existing_id"], new["item"]["id"]);
    assert_eq!(
        db.0.query_row("SELECT count(*) FROM backlog_items", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

fn fill_proposals(db: &Ledger, count: i64) {
    db.0.execute(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?)
        INSERT INTO backlog_items(repo,title,status,priority,created_at,updated_at,source,dedupe_key)
        SELECT 'orbis','Pending '||x,'proposed','P1','now','now','manual','key'||x FROM n",
        [count],
    ).unwrap();
}

#[test]
fn proposal_capacity_is_independent_and_promotion_respects_active_limit() {
    let dir = TempDir::new("intake-capacity");
    let mut db = Ledger::open(dir.path()).unwrap();
    fill_proposals(&db, intake::MAX_PROPOSALS);
    assert_eq!(
        submit(&mut db, json!({"source":"manual","title":"overflow"})),
        Err(Error::Conflict)
    );
    db.upsert(&Entry {
        repo: "orbis".into(),
        title: "Runnable".into(),
        ..Default::default()
    })
    .unwrap();
    db.schedule_item("orbis", &scheduled_work::tests::run("s", "Audit", "o1"))
        .unwrap();
    db.0.execute(
        "WITH RECURSIVE n(x) AS (VALUES(3) UNION ALL SELECT x+1 FROM n WHERE x<?)
        INSERT INTO backlog_items(repo,title,status,priority,created_at,updated_at)
        SELECT 'orbis','work','todo','P2','now','now' FROM n",
        [MAX_ACTIVE_BACKLOG_ITEMS],
    )
    .unwrap();
    assert!(matches!(
        db.promote("BL-0001", Default::default()),
        Err(Error::Conflict)
    ));
}

#[test]
fn summary_ranks_runnable_tasks_before_pending_proposals() {
    let dir = TempDir::new("intake-summary");
    let mut db = Ledger::open(dir.path()).unwrap();
    fill_proposals(&db, snapshot::MAX_SUMMARY_ITEMS);
    db.upsert(&Entry {
        repo: "orbis".into(),
        title: "Runnable".into(),
        ..Default::default()
    })
    .unwrap();
    // Even a P0 proposal must not consume the reserved urgent work slots.
    db.0.execute("UPDATE backlog_items SET priority='P0' WHERE id='BL-0001'", []).unwrap();
    let summary = db.summary().unwrap();
    assert!(summary.find("Runnable").unwrap() < summary.find("Pending 1").unwrap());
}
