use super::*;
use crate::storage::tests::TempDir;

fn pragma(conn: &Connection, name: &str) -> i64 {
    conn.pragma_query_value(None, name, |row| row.get(0))
        .unwrap()
}

/// Grow the WAL by about `mib` in one commit, with automatic checkpoints off.
fn grow_wal(db: &Connection, mib: i64) {
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE IF NOT EXISTS bulk(x);",
    )
    .unwrap();
    if mib == 0 {
        return;
    }
    db.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
             INSERT INTO bulk SELECT zeroblob(1048576) FROM n",
        [mib],
    )
    .unwrap();
}

fn outcome(reports: &[StoreReport], id: &str) -> StoreOutcome {
    reports.iter().find(|r| r.id == id).unwrap().outcome
}

fn failure_hint(reports: &[StoreReport], id: &str) -> &'static str {
    match outcome(reports, id) {
        StoreOutcome::Failed { hint } => hint,
        other => panic!("{id}: expected a failure, got {other:?}"),
    }
}

fn wal_len(path: &Path) -> u64 {
    std::fs::metadata(sidecar_path(path, "-wal")).unwrap().len()
}

#[test]
fn wal_size_decides_how_far_a_pass_escalates() {
    let dir = TempDir::new("orbis-dbm-tiers");
    let run = |name: &str, mib| {
        let path = dir.path().join(name);
        let db = Connection::open(&path).unwrap();
        grow_wal(&db, mib);
        let before = wal_len(&path);
        (before, maintain(&db).unwrap(), wal_len(&path))
    };
    let (_, small, _) = run("small.sqlite3", 0);
    assert_eq!(small, Checkpoint::Small);
    let (_, normal, _) = run("normal.sqlite3", 4);
    assert_eq!(normal, Checkpoint::Passive);
    let (before, over, after) = run("over.sqlite3", 18);
    assert!(before > WAL_STEADY_BYTES && before < WAL_CEILING_BYTES);
    assert_eq!((over, after), (Checkpoint::Truncated, 0));
    let (before, huge, after) = run("huge.sqlite3", 33);
    assert!(before >= WAL_CEILING_BYTES);
    assert_eq!((huge, after), (Checkpoint::Truncated, 0));
}

/// Sustained writes with a pass between batches, as the ticker does.
#[test]
fn repeated_writes_keep_the_wal_file_bounded() {
    let dir = TempDir::new("orbis-dbm-steady");
    let path = dir.path().join("steady.sqlite3");
    let db = Connection::open(&path).unwrap();
    for _ in 0..6 {
        grow_wal(&db, 7);
        assert!(wal_len(&path) < WAL_CEILING_BYTES);
        maintain(&db).unwrap();
        assert!(wal_len(&path) <= WAL_STEADY_BYTES);
    }
}

#[test]
fn a_lasting_reader_is_waited_for_only_after_several_passes() {
    let dir = TempDir::new("orbis-dbm-pinned");
    let path = dir.path().join("pinned.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.busy_timeout(Duration::ZERO).unwrap();
    grow_wal(&db, 1);
    let reader = Connection::open(&path).unwrap();
    reader
        .execute_batch("BEGIN; SELECT count(*) FROM bulk;")
        .unwrap();
    grow_wal(&db, 1);
    for _ in 1..PINNED_PASSES_LIMIT {
        assert_eq!(maintain(&db).unwrap(), Checkpoint::Pinned);
    }
    assert_eq!(maintain(&db).unwrap(), Checkpoint::Busy);
    reader.execute_batch("COMMIT").unwrap();
    assert_eq!(maintain(&db).unwrap(), Checkpoint::Passive);
}

#[test]
fn a_blocked_truncate_waits_briefly_and_restores_the_callers_timeout() {
    const CALLER_TIMEOUT: Duration = Duration::from_secs(30);
    let dir = TempDir::new("orbis-dbm-defer");
    let path = dir.path().join("defer.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.busy_timeout(CALLER_TIMEOUT).unwrap();
    grow_wal(&db, 0);
    let reader = Connection::open(&path).unwrap();
    reader
        .execute_batch("BEGIN; SELECT count(*) FROM bulk;")
        .unwrap();
    db.execute("INSERT INTO bulk VALUES(1)", []).unwrap();

    let started = Instant::now();
    truncate_wal_or_defer(&db);
    assert!(started.elapsed() < CALLER_TIMEOUT / 2);
    assert_eq!(
        pragma(&db, "busy_timeout"),
        CALLER_TIMEOUT.as_millis() as i64
    );
    assert!(truncate_pending(&db));

    reader.execute_batch("COMMIT").unwrap();
    truncate_wal_or_defer(&db);
    assert!(!truncate_pending(&db));
    assert_eq!(wal_len(&path), 0);
}

#[test]
fn a_pass_shrinks_a_fragmented_file_and_checks_it_within_the_budget() {
    let dir = TempDir::new("orbis-dbm-reclaim");
    let path = dir.path().join("telemetry.sqlite");
    let db = Connection::open(&path).unwrap();
    coach_sqlite::enable_wal(&db, Duration::ZERO).unwrap();
    grow_wal(&db, 4);
    db.execute_batch("CREATE TABLE keep(x); INSERT INTO keep VALUES(1); DELETE FROM bulk;")
        .unwrap();
    let (free, pages) = (pragma(&db, "freelist_count"), pragma(&db, "page_count"));
    assert!(free > RECLAIM_PAGES_PER_PASS);

    let mut check = Connection::open(&path).unwrap();
    let started = Instant::now();
    assert_eq!(
        first_visit_check(&mut check, &path).unwrap(),
        Health::Healthy
    );
    assert!(started.elapsed() < QUICK_CHECK_BUDGET);

    let reports = maintain_runtime_stores(dir.path(), None);
    assert!(matches!(
        outcome(&reports, "telemetry"),
        StoreOutcome::Maintained(_)
    ));
    assert_eq!(free - pragma(&db, "freelist_count"), RECLAIM_PAGES_PER_PASS);
    assert!(pragma(&db, "page_count") < pages);
    let kept = check.query_row("SELECT x FROM keep", [], |r| r.get::<_, i64>(0));
    assert_eq!(kept.unwrap(), 1);
}

#[test]
fn a_damaged_store_is_reported_and_not_written_to() {
    let dir = TempDir::new("orbis-dbm-damaged");
    let path = dir.path().join("telemetry.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE t(x);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<200)
             INSERT INTO t SELECT randomblob(2000) FROM n;",
    )
    .unwrap();
    drop(db);
    let mut bytes = std::fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle..middle + 8192].fill(0xA5);
    std::fs::write(&path, &bytes).unwrap();
    for _ in 0..2 {
        let reports = maintain_runtime_stores(dir.path(), None);
        let hint = failure_hint(&reports, "telemetry");
        assert!(hint.contains("SQLITE_CORRUPT"), "unexpected hint: {hint}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn runtime_pass_covers_the_index_and_lesson_stores() {
    let state = TempDir::new("orbis-dbm-state");
    let fw = TempDir::new("orbis-dbm-fw");
    std::fs::create_dir_all(fw.path().join("index/vectors")).unwrap();
    std::fs::create_dir_all(fw.path().join("lessons")).unwrap();
    for rel in [
        "index/symbols.sqlite3",
        "index/docs.sqlite3",
        "index/vectors/symbols.vectors.sqlite3",
        "lessons/lessons.sqlite3",
    ] {
        let db = Connection::open(fw.path().join(rel)).unwrap();
        db.execute_batch("CREATE TABLE vectors(scope TEXT, digest TEXT, vec BLOB, scale REAL);")
            .unwrap();
    }
    let reports = maintain_runtime_stores(state.path(), Some(fw.path()));
    for id in ["symbols", "docs", "vectors", "lessons"] {
        assert!(
            reports
                .iter()
                .any(|r| r.id == id && r.outcome == StoreOutcome::Maintained(Checkpoint::NoWal)),
            "{id} was not maintained: {reports:?}"
        );
    }
}

#[test]
fn incremental_pass_is_bounded_and_preserves_live_rows() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA page_size=1024; PRAGMA auto_vacuum=INCREMENTAL;
            CREATE TABLE keep(value); INSERT INTO keep VALUES('retained');
            CREATE TABLE waste(value); INSERT INTO waste VALUES(zeroblob(2097152)); DROP TABLE waste;").unwrap();
    let before = pragma(&db, "freelist_count");
    assert!(before > RECLAIM_PAGES_PER_PASS);
    assert_eq!(maintain(&db).unwrap(), Checkpoint::NoWal);
    let freed = before - pragma(&db, "freelist_count");
    assert_eq!(freed, RECLAIM_PAGES_PER_PASS);
    assert_eq!(pragma(&db, "journal_size_limit"), JOURNAL_SIZE_LIMIT_BYTES);
    let kept = db.query_row("SELECT value FROM keep", [], |r| r.get::<_, String>(0));
    assert_eq!(kept.unwrap(), "retained");
}

#[test]
fn leaves_caller_transaction_intact() {
    let mut db = Connection::open_in_memory().unwrap();
    let tx = db.transaction().unwrap();
    assert!(maintain(&tx).is_err());
    assert!(!tx.is_autocommit());
}

#[test]
fn wal_checkpoint_retries_after_reader_releases_snapshot() {
    let dir = TempDir::new("orbis-dbm-retry");
    let path = dir.path().join("retry.sqlite");
    let db = Connection::open(&path).unwrap();
    db.busy_timeout(Duration::ZERO).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; CREATE TABLE items(id); INSERT INTO items VALUES(1);",
    )
    .unwrap();
    let reader = Connection::open(&path).unwrap();
    reader.execute_batch("BEGIN; SELECT * FROM items;").unwrap();
    db.execute("INSERT INTO items VALUES(2)", []).unwrap();
    grow_wal(&db, 18);
    assert_eq!(maintain(&db).unwrap(), Checkpoint::Busy);
    assert!(wal_len(&path) > WAL_STEADY_BYTES);
    reader.execute_batch("COMMIT").unwrap();
    assert_eq!(maintain(&db).unwrap(), Checkpoint::Truncated);
    assert_eq!(wal_len(&path), 0);
    assert_eq!(pragma(&db, "journal_size_limit"), JOURNAL_SIZE_LIMIT_BYTES);
    assert_eq!(pragma(&db, "auto_vacuum"), 0);
    let rows = reader.query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0));
    assert_eq!(rows.unwrap(), 2);
}

#[test]
fn canonical_store_pass_skips_missing_and_checkpoints_existing_wal() {
    let temp = TempDir::new("orbis-dbm-stores");
    let dir = temp.path();
    let turns_path = dir.join("prompt-turns.sqlite3");
    let db = Connection::open(&turns_path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1);")
        .unwrap();
    grow_wal(&db, 2);

    let reports = maintain_canonical_stores(dir);
    assert_eq!(
        outcome(&reports, "prompt_turns"),
        StoreOutcome::Maintained(Checkpoint::Passive)
    );
    drop(db);
    assert_eq!(outcome(&reports, "backlog"), StoreOutcome::SkippedMissing);
    assert!(!dir.join("backlog.sqlite3").exists());
    assert_eq!(
        outcome(&reports, "project_memory"),
        StoreOutcome::SkippedMissing
    );
    assert!(!dir.join("index").exists());
}

#[test]
fn canonical_store_pass_maps_corrupt_file_to_user_facing_hint() {
    let temp = TempDir::new("orbis-dbm-bad");
    let dir = temp.path();
    std::fs::write(dir.join("backlog.sqlite3"), b"not a valid sqlite database").unwrap();

    let reports = maintain_canonical_stores(dir);
    let hint = failure_hint(&reports, "backlog");
    assert!(hint.contains("SQLITE_NOTADB"), "unexpected hint: {hint}");
}

#[test]
fn ticker_respects_interval_and_runs_background_pass() {
    let temp = TempDir::new("orbis-dbm-tick");
    let dir = temp.path();
    let db_path = dir.join("backlog.sqlite3");
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
             CREATE TABLE t(x); INSERT INTO t VALUES(42);",
    )
    .unwrap();
    grow_wal(&db, 18);
    assert!(
        wal_len(&db_path) > 0,
        "WAL must be non-empty before the pass"
    );

    let future = DbMaintenanceTicker::with_interval(dir.to_owned(), Duration::from_secs(3600));
    assert!(!future.spawn_tick_if_due(()));

    let due = DbMaintenanceTicker::with_interval(dir.to_owned(), Duration::ZERO);
    due.in_flight.store(true, Ordering::Release);
    assert!(
        !due.spawn_tick_if_due(()),
        "must not overlap in-flight pass"
    );
    due.in_flight.store(false, Ordering::Release);

    assert!(due.spawn_tick_if_due(()));
    for _ in 0..500 {
        if !due.in_flight.load(Ordering::Acquire) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!due.in_flight.load(Ordering::Acquire));
    assert_eq!(wal_len(&db_path), 0);
    drop(db);
}

#[test]
fn canonical_store_pass_fails_closed_on_dangling_parent_and_sidecar_redirects() {
    let temp = TempDir::new("orbis-dbm-redir");
    let dir = temp.path();
    let target = dir.join("real-target");
    std::fs::create_dir_all(&target).unwrap();

    let _dangling_index =
        crate::storage::tests::RedirectGuard::new(dir.join("index"), &dir.join("missing"));
    let db_path = dir.join("backlog.sqlite3");
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch("CREATE TABLE t(x);").unwrap();
    drop(db);
    let _wal_redirect =
        crate::storage::tests::RedirectGuard::new(sidecar_path(&db_path, "-wal"), &target);

    let reports = maintain_canonical_stores(dir);
    assert!(failure_hint(&reports, "project_memory").contains("SQLITE_CANTOPEN"));
    assert!(failure_hint(&reports, "backlog").contains("SQLITE_CANTOPEN"));
}

#[test]
fn w24_background_denied_vacuum_still_checkpoints_and_manual_reclaim_works() {
    let dir = TempDir::new("pressure-vacuum");
    let db = Connection::open(dir.path().join("vacuum.sqlite")).unwrap();
    db.execute_batch("PRAGMA page_size=1024; PRAGMA auto_vacuum=INCREMENTAL;")
        .unwrap();
    grow_wal(&db, 3);
    db.execute_batch("DROP TABLE bulk").unwrap();
    let before = pragma(&db, "freelist_count");
    assert!(before > RECLAIM_PAGES_PER_PASS);
    let budget = crate::resource_telemetry::Background::default();
    let _busy = budget.acquire().unwrap();
    let db = std::thread::spawn(move || {
        RECLAIM_BUDGET.with(|slot| assert!(slot.set(budget).is_ok()));
        assert_eq!(maintain(&db).unwrap(), Checkpoint::Passive);
        assert_eq!(pragma(&db, "freelist_count"), before);
        db
    })
    .join()
    .unwrap();
    maintain(&db).unwrap();
    assert_eq!(
        before - pragma(&db, "freelist_count"),
        RECLAIM_PAGES_PER_PASS
    );
}
