use super::*;
use crate::storage::tests::TempDir;

fn ledger() -> Ledger {
    Ledger::open(&crate::storage::tests::temp_root("fw-ledger")).unwrap()
}
fn entry(branch: &str) -> Entry {
    Entry {
        repo: "fw".into(),
        title: "build queue".into(),
        branch: Some(branch.into()),
        ..Default::default()
    }
}
fn close() -> Close {
    Close {
        claim_fence_epoch: None,
        status: "done".into(),
        receipt: TerminalReceipt {
            kind: "merged_pr".into(),
            reference: "fw#14".into(),
            at: Utc::now(),
            note: "verified".into(),
        },
    }
}
fn events(db: &Ledger) -> i64 {
    db.0.query_row("SELECT count(*) FROM backlog_events", [], |r| r.get(0))
        .unwrap()
}
#[test]
fn operator_receipt_waits_for_refill_reconciliation() {
    let mut db = ledger();
    let id = db.upsert(&entry("refill")).unwrap();
    db.0.execute_batch(
        "INSERT INTO refill_claims(item_id,run_id,claimed_at,owner_pid,epoch,heartbeat_ms)
         SELECT id,'run',updated_at,1,'epoch',1 FROM backlog_items;
         INSERT INTO refill_launching VALUES('run');"
    ).unwrap();
    assert_eq!(db.close(&id, close()), Err(Error::Conflict));
    let pending = "SELECT 1 FROM refill_claims JOIN refill_launching USING(run_id)
                   JOIN backlog_items ON id=item_id WHERE terminal_receipt_json IS NULL";
    assert!(db.0.prepare(pending).unwrap().exists([]).unwrap());
    db.0.execute_batch("DELETE FROM refill_claims").unwrap();
    db.close(&id, close()).unwrap();
}

#[test]
fn writer_epoch_is_atomic_across_handles_and_reopen() {
    let root = TempDir::new("backlog-fence");
    let open = |epoch| Ledger::open_fenced(root.path(), epoch).unwrap();
    let mut old = open(7);
    let id = old.upsert(&entry("one")).unwrap();
    open(7).upsert(&entry("two")).unwrap();
    assert_eq!(open(9).close("unknown", close()), Err(Error::Missing));
    open(8).upsert(&entry("three")).unwrap();
    let stale = Err(Error::StaleFenceEpoch(StaleFenceEpoch {
        incoming: 7,
        current: 8,
    }));
    assert_eq!(old.close(&id, close()), stale);
    assert_eq!(events(&old), 3);
    drop(old);
    assert_eq!(open(7).close(&id, close()), stale);
    assert_eq!(open(8).close(&id, close()), Ok(()));
    open(u64::MAX).upsert(&entry("four")).unwrap();
    let mut ordinary = Ledger::open(root.path()).unwrap();
    let editable = ordinary.upsert(&entry("local")).unwrap();
    ordinary.close(&editable, close()).unwrap();
    assert_eq!(
        open(0).upsert(&entry("five")),
        Err(Error::StaleFenceEpoch(StaleFenceEpoch {
            incoming: 0,
            current: u64::MAX,
        }))
    );
}

#[test]
fn identity_is_active_and_repo_scoped() {
    let mut db = ledger();
    let mut e = entry("queue");
    e.priority = Some("P0".into());
    assert_eq!(db.upsert(&e).unwrap(), "BL-0001");
    e.pr_number = Some(14);
    e.priority = None;
    assert_eq!(db.upsert(&e).unwrap(), "BL-0001");
    e.repo = "other".into();
    assert_eq!(db.upsert(&e).unwrap(), "BL-0002");
    e.repo = "fw".into();
    e.branch = Some("renamed".into());
    assert_eq!(db.upsert(&e).unwrap(), "BL-0001");
    assert!(db.summary().unwrap().contains("P0 BL-0001"));
    db.close("BL-0001", close()).unwrap();
    assert_eq!(db.upsert(&e).unwrap(), "BL-0003");
    assert_eq!(events(&db), 6);
    assert!(!db.summary().unwrap().contains("BL-0001"));
}
#[test]
fn terminal_requires_consistent_complete_receipt() {
    let mut db = ledger();
    let id = db.upsert(&entry("a")).unwrap();
    for status in ["done", "dropped", "unknown"] {
        assert_eq!(
            db.upsert(&Entry {
                status: Some(status.into()),
                ..entry("a")
            }),
            Err(Error::Invalid)
        );
    }
    for (kind, reference, note) in [
        ("bogus", "x", "y"),
        ("merged_pr", " ", "y"),
        ("merged_pr", "x", ""),
        ("dropped_by_owner", "x", "y"),
    ] {
        let mut c = close();
        c.receipt.kind = kind.into();
        c.receipt.reference = reference.into();
        c.receipt.note = note.into();
        assert_eq!(db.close(&id, c), Err(Error::Invalid));
    }
    assert_eq!(events(&db), 1);
    let mut c = close();
    c.status = "dropped".into();
    c.receipt.kind = "dropped_by_owner".into();
    db.close(&id, c).unwrap();
    assert_eq!(db.close(&id, close()), Err(Error::Conflict));
    assert!(
        db.0.execute("UPDATE backlog_events SET at='changed'", [])
            .is_err()
    );
    assert!(db.0.execute("DELETE FROM backlog_events", []).is_err());
}
#[test]
fn audit_failure_rolls_back_writes() {
    let mut db = ledger();
    let id = db.upsert(&entry("retained")).unwrap();
    assert!(db.0.execute("DELETE FROM backlog_items", []).is_err());
    db.0.execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON backlog_events BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap();
    assert_eq!(db.close(&id, close()), Err(Error::Conflict));
    assert_eq!(db.upsert(&entry("lost")), Err(Error::Conflict));
    assert_eq!(events(&db), 1);
    assert!(db.summary().unwrap().contains(&id));
    assert_eq!(backlog_documents(&db).unwrap().len(), 1);
}
#[test]
fn concurrent_writers_share_identity() {
    let dir = crate::storage::tests::temp_root("backlog-writers");
    let first = Ledger::open(&dir).unwrap();
    let second = Ledger::open(&dir).unwrap();
    let mode: String = first
        .0
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    let handles = [first, second]
        .map(|mut db| std::thread::spawn(move || db.upsert(&entry("shared")).unwrap()));
    for handle in handles {
        assert_eq!(handle.join().unwrap(), "BL-0001");
    }
    assert_eq!(events(&Ledger::open(&dir).unwrap()), 2);
}
#[test]
fn reconcile_preserves_absent_items_and_rolls_back_conflicts() {
    let mut db = ledger();
    let pr = Entry {
        pr_number: Some(14),
        ..entry("review")
    };
    db.reconcile(&[pr, entry("other")], None).unwrap();
    db.reconcile(&[], Some("offline\nretry")).unwrap();
    let before = db.summary().unwrap();
    assert!(before.contains("offline retry") && before.contains("BL-0002"));
    let conflict = Entry {
        pr_number: Some(14),
        ..entry("other")
    };
    assert_eq!(
        db.reconcile(&[entry("new"), conflict], None),
        Err(Error::Conflict)
    );
    assert_eq!(db.summary().unwrap(), before);
    assert_eq!(events(&db), 2);
}
#[test]
fn summary_caps_whole_lines_after_p0_and_orphans() {
    let mut db = ledger();
    let mut rows: Vec<_> = (0..80)
        .map(|i| Entry {
            title: "mixed\nline".repeat(12),
            ..entry(&i.to_string())
        })
        .collect();
    rows.push(Entry {
        status: Some("orphan_no_pr".into()),
        priority: Some("P3".into()),
        ..entry("orphan")
    });
    for i in 0..2 {
        rows.push(Entry {
            priority: Some("P0".into()),
            ..entry(&format!("urgent{i}"))
        });
    }
    db.reconcile(&rows, None).unwrap();
    let out = db.summary().unwrap();
    assert_eq!(out, db.summary().unwrap());
    assert!(out.len() <= snapshot::MAX_SUMMARY_BYTES);
    let lines: Vec<_> = out.lines().filter(|s| s.starts_with("- ")).collect();
    assert!(
        lines[0].contains("BL-0082")
            && lines[1].contains("BL-0083")
            && lines[2].contains("BL-0081")
    );
    assert!(!out.contains("mixed\nline"));
    assert!(out.ends_with(&format!("+{} more\n", rows.len() - lines.len())));
}
#[test]
fn rag_projects_active_and_historical_items() {
    let mut db = ledger();
    let old = db.upsert(&entry("old")).unwrap();
    db.close(&old, close()).unwrap();
    let new = db.upsert(&entry("new")).unwrap();
    let docs = backlog_documents(&db).unwrap();
    assert_eq!(docs.len(), 2);
    assert!(
        docs.iter()
            .all(|d| d.source == "backlog" && d.text.contains("build queue"))
    );
    assert!(docs.iter().any(|d| d.id == old && d.text.contains("fw#14")));
    assert!(docs.iter().any(|d| d.id == new && d.text.contains("todo")));
}

#[test]
fn malformed_receipts_cannot_bypass_sql_constraints() {
    let mut db = ledger();
    db.upsert(&entry("active")).unwrap();
    assert!(
        db.0.execute(
            "UPDATE backlog_items SET status='done',terminal_receipt_json='{}'",
            []
        )
        .is_err()
    );
    assert_eq!(
        db.reconcile(
            &[Entry {
                branch: None,
                ..entry("a")
            }],
            None
        ),
        Err(Error::Invalid)
    );
    assert_eq!(events(&db), 1);
}

#[test]
fn p0_overflow_never_silently_omits_urgent_work() {
    let mut db = ledger();
    let rows: Vec<_> = (0..60)
        .map(|i| Entry {
            priority: Some("P0".into()),
            title: "x".repeat(160),
            ..entry(&i.to_string())
        })
        .collect();
    db.reconcile(&rows, None).unwrap();
    let out = db.summary().unwrap();
    let shown = out.lines().filter(|l| l.starts_with("- P0 ")).count();
    assert_eq!(shown as i64, snapshot::MAX_SUMMARY_P0_ITEMS);
    assert!(out.len() <= snapshot::MAX_SUMMARY_BYTES);
    assert!(out.ends_with(&format!("+{} more P0\n", rows.len() - shown)));
}

#[test]
fn backlog_field_byte_limits_and_composer() {
    let mut db = ledger();
    for (field, max) in [
        ("title", MAX_TITLE_BYTES),
        ("repo", MAX_REPO_BYTES),
        ("notes", MAX_NOTES_BYTES),
        ("owner", MAX_OWNER_BYTES),
        ("source", MAX_SOURCE_BYTES),
        ("branch", MAX_BRANCH_BYTES),
        ("worktree", MAX_WORKTREE_BYTES),
        ("head_sha", MAX_HEAD_SHA_BYTES),
    ] {
        let mut data = serde_json::to_value(entry(field)).unwrap();
        data[field] = "\u{e9}".repeat(max / 2).into();
        db.upsert(&serde_json::from_value(data.clone()).unwrap())
            .unwrap();
        data[field] = ("\u{e9}".repeat(max / 2) + "x").into();
        assert_eq!(
            db.upsert(&serde_json::from_value(data).unwrap()),
            Err(Error::Invalid),
            "{field}"
        );
    }
    let mut c = close();
    c.receipt.note = "x".repeat(MAX_RECEIPT_NOTE_BYTES + 1);
    assert_eq!(db.close("BL-0001", c), Err(Error::Invalid));
    let dir = crate::storage::tests::temp_root("backlog-prompt");
    let store = crate::feature_requests::FeatureRequestStore::new(&dir);
    assert_eq!(
        save_prompt(&mut false, &store, "fw".into(), "x".repeat(MAX_TITLE_BYTES + 1), None).status,
        400
    );
}

#[test]
fn normalized_identity_and_supersession() {
    let mut db = ledger();
    let mut row = entry("branch");
    row.repo = " Org/Repo ".into();
    let first = db.upsert(&row).unwrap();
    row.repo = "org/repo.git".into();
    assert_eq!(db.upsert(&row).unwrap(), first);
    let supersede = |reference: &str| {
        let mut c = close();
        c.status = "dropped".into();
        c.receipt.kind = "superseded_by".into();
        c.receipt.reference = reference.into();
        c
    };
    for bad in [&first[..], "BL-0002", "bogus"] {
        assert_eq!(db.close(&first, supersede(bad)), Err(Error::Invalid));
    }
    let second = db.upsert(&entry("replacement")).unwrap();
    db.close(&first, supersede(&second)).unwrap();
}

#[test]
fn capacity_allows_updates_and_bounds_projections() {
    let mut db = ledger();
    let first = db.upsert(&entry("existing")).unwrap();
    db.0.execute(
        "WITH RECURSIVE n(x) AS (VALUES(2) UNION ALL SELECT x+1 FROM n WHERE x<?)
        INSERT INTO backlog_items(repo,title,status,priority,created_at,updated_at)
        SELECT 'fw','title','todo','P2','now','now' FROM n",
        [MAX_ACTIVE_BACKLOG_ITEMS],
    )
    .unwrap();
    assert_eq!(db.upsert(&entry("overflow")), Err(Error::Conflict));
    assert_eq!(db.upsert(&entry("existing")).unwrap(), first);
    let list = snapshot::list(&mut db.0, Default::default()).unwrap();
    assert_eq!(list["counts"]["total"], MAX_ACTIVE_BACKLOG_ITEMS);
    assert_eq!(
        list["items"].as_array().unwrap().len(),
        snapshot::DEFAULT_LIST_LIMIT as usize
    );
    assert_eq!(
        backlog_documents(&db).unwrap().len(),
        snapshot::MAX_RAG_BACKLOG_DOCS as usize
    );
    let out = db.summary().unwrap();
    assert_eq!(
        out.matches("- P2 ").count(),
        snapshot::MAX_SUMMARY_ITEMS as usize
    );
    assert!(out.ends_with(&format!(
        "+{} more\n",
        MAX_ACTIVE_BACKLOG_ITEMS - snapshot::MAX_SUMMARY_ITEMS
    )));
    db.close(&first, close()).unwrap();
    db.upsert(&entry("overflow")).unwrap();
}

#[test]
fn summary_escapes_fields_and_counts_byte_overflow() {
    let mut db = ledger();
    let rows: Vec<_> = (0..40)
        .map(|i| Entry {
            repo: "<org>&".into(),
            title: format!("[link](url)\n*bold*|{}", "\u{1f980}".repeat(128)),
            priority: Some("P0".into()),
            ..entry(&format!("a_b\\\\{i}"))
        })
        .collect();
    db.reconcile(&rows, None).unwrap();
    db.upsert(&entry("ordinary")).unwrap();
    let out = db.summary().unwrap();
    assert!(out.contains(r"\<org\>\& a\_b\\\\0 \[link\]\(url\) \*bold\*\|"));
    assert!(out.len() <= snapshot::MAX_SUMMARY_BYTES);
    let shown = out.matches("- P0 ").count();
    assert!(shown < snapshot::MAX_SUMMARY_P0_ITEMS as usize);
    assert!(out.contains(&format!("+{} more P0\n", rows.len() - shown)));
}

#[test]
fn racing_open_reuses_the_winner_without_holding_the_cache_lock() {
    let root = TempDir::new("backlog-racing-open");
    let cache = Mutex::default();
    let mut winner = None;
    let shared = Ledger::shared_in(root.path(), &cache, |path| {
        assert!(cache.try_lock().is_ok());
        // Simulate a second caller finishing between lookup and insertion.
        winner = Some(Ledger::shared_in(
            root.path(),
            &cache,
            Ledger::open_validated,
        )?);
        Ledger::open_validated(path)
    })
    .unwrap();
    assert!(Arc::ptr_eq(&shared, &winner.unwrap()));
}

#[test]
fn shared_connection_reuses_and_bounds_cache() {
    let root = TempDir::new("backlog-shared-reuse");
    let dir = root.path();
    let cache = Mutex::default();
    let first = Ledger::shared_in(dir, &cache, Ledger::open_validated).unwrap();
    let second = Ledger::shared_in(dir, &cache, Ledger::open_validated).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    let id = first.lock().unwrap().upsert(&entry("cached")).unwrap();
    assert!(second.lock().unwrap().summary().unwrap().contains(&id));

    for i in 0..MAX_CACHED_LEDGERS {
        Ledger::shared_in(&dir.join(i.to_string()), &cache, Ledger::open_validated).unwrap();
    }
    let cache_len = cache.lock().unwrap().entries.len();
    assert!(cache_len <= MAX_CACHED_LEDGERS);

    let reopened = Ledger::shared_in(dir, &cache, Ledger::open_validated).unwrap();
    assert!(!Arc::ptr_eq(&first, &reopened));
    assert!(reopened.lock().unwrap().summary().unwrap().contains(&id));
}

#[test]
fn shared_connection_handles_concurrent_reads_and_writes() {
    let root = TempDir::new("backlog-shared-concurrent");
    let dir = root.path();
    let cache = Mutex::default();
    let writer_count = 4usize;
    let reader_count = 4usize;
    let ops_per_thread = 10usize;
    std::thread::scope(|scope| {
        for w in 0..writer_count {
            let cache = &cache;
            scope.spawn(move || {
                for i in 0..ops_per_thread {
                    let shared = Ledger::shared_in(dir, cache, Ledger::open_validated).unwrap();
                    let mut db = shared.lock().unwrap();
                    db.upsert(&entry(&format!("w{w}-i{i}"))).unwrap();
                }
            });
        }
        for _ in 0..reader_count {
            let cache = &cache;
            scope.spawn(move || {
                for _ in 0..ops_per_thread {
                    let shared = Ledger::shared_in(dir, cache, Ledger::open_validated).unwrap();
                    let mut db = shared.lock().unwrap();
                    let _ = db.summary().unwrap();
                    let _ = snapshot::list(&mut db.0, Default::default()).unwrap();
                }
            });
        }
    });
    let shared = Ledger::shared_in(dir, &cache, Ledger::open_validated).unwrap();
    let mut db = shared.lock().unwrap();
    let listed = snapshot::list(&mut db.0, Default::default()).unwrap();
    assert_eq!(
        listed["counts"]["total"],
        (writer_count * ops_per_thread) as i64
    );
    assert_eq!(events(&db), (writer_count * ops_per_thread) as i64);
}

#[test]
fn composite_indexes_exist_in_sqlite_master() {
    let root = TempDir::new("backlog-indexes");
    let db = Ledger::open(root.path()).unwrap();
    let mut stmt = db
        .0
        .prepare("SELECT name FROM sqlite_master WHERE type='index' AND name LIKE 'idx_backlog_%'")
        .unwrap();
    let names: std::collections::HashSet<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for expected in [
        "idx_backlog_active_repo_status_priority",
        "idx_backlog_active_source",
        "idx_backlog_events_item_at",
    ] {
        assert!(names.contains(expected), "missing index {expected}");
    }
}

#[test]
fn shared_connection_recovers_from_poison_and_recreated_dir() {
    let poison_dir = TempDir::new("backlog-shared-poison");
    let root = TempDir::new("backlog-shared-recreate");
    let cache = Mutex::default();
    let poisoned = Ledger::shared_in(poison_dir.path(), &cache, Ledger::open_validated).unwrap();
    let first_id = poisoned
        .lock()
        .unwrap()
        .upsert(&entry("before-panic"))
        .unwrap();
    let poison_clone = Arc::clone(&poisoned);
    let _ = std::thread::spawn(move || {
        let _guard = poison_clone.lock().unwrap();
        panic!("intentional poison test");
    })
    .join();
    assert!(poisoned.is_poisoned());
    let recovered = Ledger::shared_in(poison_dir.path(), &cache, Ledger::open_validated).unwrap();
    assert!(!Arc::ptr_eq(&poisoned, &recovered));
    assert!(
        recovered
            .lock()
            .unwrap()
            .summary()
            .unwrap()
            .contains(&first_id)
    );

    let recreate_dir = root.path();
    let initial = Ledger::shared_in(recreate_dir, &cache, Ledger::open_validated).unwrap();
    assert_eq!(
        initial.lock().unwrap().upsert(&entry("old-dir")).unwrap(),
        "BL-0001"
    );
    let weak = Arc::downgrade(&initial);
    drop(initial);
    assert!(weak.upgrade().is_some());
    // Windows requires SQLite to close its handles before removing the directory.
    #[cfg(windows)]
    {
        cache.lock().unwrap().entries.remove(recreate_dir).unwrap();
        assert!(weak.upgrade().is_none());
    }
    std::fs::remove_dir_all(recreate_dir).unwrap();
    std::fs::create_dir_all(recreate_dir).unwrap();
    let fresh = Ledger::shared_in(recreate_dir, &cache, Ledger::open_validated).unwrap();
    assert!(weak.upgrade().is_none());
    let mut fresh_db = fresh.lock().unwrap();
    assert_eq!(fresh_db.upsert(&entry("new-dir")).unwrap(), "BL-0001");
    assert_eq!(events(&fresh_db), 1);
}

#[test]
fn poisoned_cache_is_cleared_only_once() {
    let root = TempDir::new("backlog-cache-poison");
    let cache = Mutex::default();
    let first = Ledger::shared_in(root.path(), &cache, Ledger::open_validated).unwrap();
    assert!(
        std::panic::catch_unwind(|| {
            let _guard = cache.lock().unwrap();
            panic!("poison cache");
        })
        .is_err()
    );
    let recovered = Ledger::shared_in(root.path(), &cache, Ledger::open_validated).unwrap();
    assert!(!cache.is_poisoned());
    assert!(!Arc::ptr_eq(&first, &recovered));
    let reused = Ledger::shared_in(root.path(), &cache, Ledger::open_validated).unwrap();
    assert!(Arc::ptr_eq(&recovered, &reused));
}

#[test]
fn upgrades_legacy_drop_constraint_without_rewriting_history() {
    let root = TempDir::new("backlog-legacy-drop");
    let path = validate_ledger_dir(root.path()).unwrap();
    let mut db = Ledger(Connection::open(path).unwrap(), None);
    db.0.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    db.0.execute_batch(&schema::SCHEMA.replace("'dropped_by_owner',", "").replace(",'completed_by_claim'", ""))
        .unwrap();
    // `upsert` writes columns that every opened ledger has had added.
    fencing::migrate_claims(&db.0).unwrap();
    let old = db.upsert(&entry("old")).unwrap();
    let receipt = serde_json::to_string(&close().receipt)
        .unwrap()
        .replace("merged_pr", "dropped_by_ariel");
    db.0.execute(
        "UPDATE backlog_items SET status='dropped',terminal_receipt_json=?1 WHERE id=?2",
        params![receipt, old],
    )
    .unwrap();
    drop(db);
    let mut db = Ledger::open(root.path()).unwrap();
    schema::initialize(&db.0).unwrap();
    assert_eq!(events(&db), 1);
    assert_eq!(
        db.0.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i32>(0))
            .unwrap(),
        1
    );
    let item = serde_json::to_value(snapshot::item(&db.0, &old).unwrap()).unwrap();
    assert_eq!(item["terminal_receipt_json"]["kind"], "dropped_by_owner");
    assert_eq!(
        db.0.query_row("SELECT terminal_receipt_json FROM backlog_items", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        receipt
    );
    let new = db.upsert(&entry("new")).unwrap();
    assert_eq!(new, "BL-0002");
    let mut c = close();
    c.status = "dropped".into();
    c.receipt.kind = "dropped_by_owner".into();
    db.close(&new, c).unwrap();
}
#[test]
fn upgrades_a_ledger_without_leases_and_keeps_its_rows() {
    let root = TempDir::new("backlog-before-leases");
    let path = validate_ledger_dir(root.path()).unwrap();
    let start = schema::SCHEMA.find(" slice_id TEXT").unwrap();
    let end = schema::SCHEMA.find(" CHECK ((status IN").unwrap();
    let indexes = schema::SCHEMA.find("CREATE INDEX IF NOT EXISTS idx_backlog_leases").unwrap();
    let refill = schema::SCHEMA.find("CREATE TABLE IF NOT EXISTS refill_claims").unwrap();
    let old = [&schema::SCHEMA[..start], &schema::SCHEMA[end..indexes], &schema::SCHEMA[refill..]]
        .concat()
        .replace(",'completed_by_claim'", "");
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON").unwrap();
    conn.execute_batch(&old).unwrap();
    conn.execute_batch(
        "INSERT INTO backlog_items(repo,title,priority,status,created_at,updated_at)
         VALUES('fw','kept','P1','in_progress','2026-01-01T00:00:00Z','2026-01-01T00:00:00Z');
         INSERT INTO refill_claims(item_id,run_id,claimed_at,owner_pid,epoch,heartbeat_ms)
         SELECT id,'run-1','2026-01-01T00:00:00Z',1,'epoch-1',1 FROM backlog_items;",
    )
    .unwrap();
    drop(conn);
    for _ in 0..2 {
        let db = Ledger::open(root.path()).unwrap();
        let row: (String, String, Option<String>) = db.0
            .query_row("SELECT id,status,claim_lease_id FROM backlog_items", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!(row, ("BL-0001".into(), "in_progress".into(), None));
        assert_eq!(db.0.query_row("SELECT item_id FROM refill_claims", [], |r| r.get::<_, String>(0)).unwrap(), "BL-0001");
        assert!(!db.0.prepare("PRAGMA foreign_key_check").unwrap().exists([]).unwrap());
    }
    let mut db = Ledger::open(root.path()).unwrap();
    assert_eq!(db.upsert(&entry("new")).unwrap(), "BL-0002");
}
