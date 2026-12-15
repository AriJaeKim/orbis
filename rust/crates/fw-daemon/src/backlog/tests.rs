use super::*;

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
        ("dropped_by_ariel", "x", "y"),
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
    c.receipt.kind = "dropped_by_ariel".into();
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
        save_prompt(&store, "fw".into(), "x".repeat(MAX_TITLE_BYTES + 1), None).status,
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
fn shared_connection_reuses_and_bounds_cache() {
    let dir = crate::storage::tests::temp_root("backlog-shared-reuse");
    let first = Ledger::shared(&dir).unwrap();
    let second = Ledger::shared(&dir).unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    let id = first.lock().unwrap().upsert(&entry("cached")).unwrap();
    assert!(second.lock().unwrap().summary().unwrap().contains(&id));

    for i in 0..MAX_CACHED_LEDGERS {
        let extra = crate::storage::tests::temp_root(&format!("backlog-shared-evict-{i}"));
        let _ = Ledger::shared(&extra).unwrap();
    }
    let cache_len = SHARED_LEDGERS
        .get()
        .unwrap()
        .lock()
        .unwrap()
        .entries
        .len();
    assert!(cache_len <= MAX_CACHED_LEDGERS);

    let reopened = Ledger::shared(&dir).unwrap();
    assert!(!Arc::ptr_eq(&first, &reopened));
    assert!(reopened.lock().unwrap().summary().unwrap().contains(&id));
}

#[test]
fn shared_connection_handles_concurrent_reads_and_writes() {
    let dir = crate::storage::tests::temp_root("backlog-shared-concurrent");
    let writer_count = 4usize;
    let reader_count = 4usize;
    let ops_per_thread = 10usize;
    let mut handles = Vec::with_capacity(writer_count + reader_count);

    for w in 0..writer_count {
        let dir = dir.clone();
        handles.push(std::thread::spawn(move || {
            for i in 0..ops_per_thread {
                let shared = Ledger::shared(&dir).unwrap();
                let mut db = shared.lock().unwrap();
                db.upsert(&entry(&format!("w{w}-i{i}"))).unwrap();
            }
        }));
    }
    for _ in 0..reader_count {
        let dir = dir.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..ops_per_thread {
                let shared = Ledger::shared(&dir).unwrap();
                let mut db = shared.lock().unwrap();
                let _ = db.summary().unwrap();
                let _ = snapshot::list(&mut db.0, Default::default()).unwrap();
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    let shared = Ledger::shared(&dir).unwrap();
    let mut db = shared.lock().unwrap();
    let listed = snapshot::list(&mut db.0, Default::default()).unwrap();
    assert_eq!(listed["counts"]["total"], (writer_count * ops_per_thread) as i64);
    assert_eq!(events(&db), (writer_count * ops_per_thread) as i64);
}

#[test]
fn composite_indexes_exist_in_sqlite_master() {
    let db = ledger();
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
    let poison_dir = crate::storage::tests::temp_root("backlog-shared-poison");
    let poisoned = Ledger::shared(&poison_dir).unwrap();
    let first_id = poisoned.lock().unwrap().upsert(&entry("before-panic")).unwrap();
    let poison_clone = Arc::clone(&poisoned);
    let _ = std::thread::spawn(move || {
        let _guard = poison_clone.lock().unwrap();
        panic!("intentional poison test");
    })
    .join();
    assert!(poisoned.is_poisoned());
    let recovered = Ledger::shared(&poison_dir).unwrap();
    assert!(!Arc::ptr_eq(&poisoned, &recovered));
    assert!(
        recovered
            .lock()
            .unwrap()
            .summary()
            .unwrap()
            .contains(&first_id)
    );

    let recreate_dir = crate::storage::tests::temp_root("backlog-shared-recreate");
    {
        let initial = Ledger::shared(&recreate_dir).unwrap();
        assert_eq!(
            initial.lock().unwrap().upsert(&entry("old-dir")).unwrap(),
            "BL-0001"
        );
    }
    #[cfg(windows)]
    for i in 0..MAX_CACHED_LEDGERS {
        let filler = crate::storage::tests::temp_root(&format!("backlog-recreate-evict-{i}"));
        let _ = Ledger::shared(&filler).unwrap();
    }
    std::fs::remove_dir_all(&recreate_dir).unwrap();
    std::fs::create_dir_all(&recreate_dir).unwrap();
    let fresh = Ledger::shared(&recreate_dir).unwrap();
    let mut fresh_db = fresh.lock().unwrap();
    assert_eq!(fresh_db.upsert(&entry("new-dir")).unwrap(), "BL-0001");
    assert_eq!(events(&fresh_db), 1);
}
