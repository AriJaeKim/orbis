use super::*;
use crate::threads::{NewMessage, NewThread};
use chrono::Utc;
use serde_json::json;
use std::sync::{
    Arc, Barrier,
    atomic::{AtomicBool, Ordering},
};

fn sample_rows() -> Vec<Value> {
    vec![
        json!({
            "id": "orbis",
            "name": "Fleet Watch / Orbis",
            "workspace": "claude-usage-watch",
            "repoTag": "AriJaeKim/orbis · Workspace",
            "orchestrator_thread_id": "proj_orbis",
            "threads": [{"id": "proj_orbis", "title": "Fleet Watch / Orbis"}],
            "queue": [{"id": "q-1", "title": "Manual task", "status": "queued"}]
        }),
        json!({
            "id": "elnath",
            "name": "Elnath",
            "workspace": "elnath",
            "repoTag": "elnath · Workspace",
            "threads": [],
            "queue": []
        }),
    ]
}

fn seed_threads(store: &ThreadStore) {
    let now = Utc::now();
    store
        .ensure_project_thread_at("orbis", Some("Fleet Watch / Orbis"), now)
        .unwrap();
    let extra = store
        .create_thread(
            NewThread {
                id: Some("thr_orbis_extra".into()),
                title: "Fix Orbis queue".into(),
                provider: "codex".into(),
                model: "auto".into(),
                project_id: Some("orbis".into()),
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            &extra.id,
            NewMessage {
                id: None,
                role: "assistant".into(),
                content: "x".repeat(4096),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .create_thread(
            NewThread {
                id: Some("thr_unassigned_elnath".into()),
                title: "Elnath shader pass".into(),
                provider: "claude".into(),
                model: "auto".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    let archived = store
        .create_thread(
            NewThread {
                id: Some("thr_orbis_archived".into()),
                title: "Old Orbis thread".into(),
                provider: "claude".into(),
                model: "auto".into(),
                project_id: Some("orbis".into()),
            },
            now,
        )
        .unwrap();
    store
        .patch_thread(
            &archived.id,
            crate::threads::ThreadPatch {
                archived: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
}

fn compute_with_store(
    dir: &Path,
    rows: &[Value],
    store: Option<&ThreadStore>,
) -> BTreeMap<String, ProjectCounts> {
    let threads = store.and_then(|s| s.list_metadata().ok());
    compute_with_metadata(
        rows,
        threads.as_deref(),
        read_t3_inventory(dir, store.is_some()).as_ref(),
        read_active_backlog_rows(dir),
    )
}

#[test]
fn computes_thread_and_backlog_counts_deterministically() {
    let dir = crate::storage::tests::temp_root("project-counts");
    let store = ThreadStore::open(&dir).unwrap();
    seed_threads(&store);

    let mut ledger = Ledger::open(&dir).unwrap();
    ledger
        .upsert(&crate::backlog::Entry {
            repo: "AriJaeKim/orbis".into(),
            title: "Fix project counts".into(),
            priority: Some("P2".into()),
            status: Some("todo".into()),
            owner: None,
            source: Some("test".into()),
            branch: None,
            worktree: None,
            pr_number: None,
            head_sha: None,
            notes: None,
            ..Default::default()
        })
        .unwrap();
    ledger
        .upsert(&crate::backlog::Entry {
            repo: "elnath".into(),
            title: "Elnath map gen".into(),
            priority: Some("P2".into()),
            status: Some("in_progress".into()),
            owner: None,
            source: Some("test".into()),
            branch: None,
            worktree: None,
            pr_number: None,
            head_sha: None,
            notes: None,
            ..Default::default()
        })
        .unwrap();
    drop(ledger);

    let rows = sample_rows();
    let counts = compute_with_store(&dir, &rows, Some(&store));
    assert_eq!(counts["orbis"].daemon_threads, 2);
    assert_eq!(counts["orbis"].threads, 2);
    assert_eq!(counts["orbis"].backlog_items, Some(1));
    assert!(counts["orbis"].backlog_available);
    assert_eq!(counts["orbis"].backlog_error, None);
    assert_eq!(counts["orbis"].queue, 2);

    assert_eq!(counts["elnath"].daemon_threads, 1);
    assert_eq!(counts["elnath"].threads, 1);
    assert_eq!(counts["elnath"].backlog_items, Some(1));
    assert!(counts["elnath"].backlog_available);
    assert_eq!(counts["elnath"].backlog_error, None);
    assert_eq!(counts["elnath"].queue, 1);

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn valid_empty_backlog_db_reports_available_zero() {
    let dir = crate::storage::tests::temp_root("project-counts-empty-db");
    let store = ThreadStore::open(&dir).unwrap();
    seed_threads(&store);
    let ledger = Ledger::open(&dir).unwrap();
    drop(ledger);

    let rows = sample_rows();
    let counts = compute_with_store(&dir, &rows, Some(&store));
    assert_eq!(counts["orbis"].daemon_threads, 2);
    assert_eq!(counts["orbis"].threads, 2);
    assert_eq!(counts["orbis"].backlog_items, Some(0));
    assert!(counts["orbis"].backlog_available);
    assert_eq!(counts["orbis"].backlog_error, None);
    assert_eq!(counts["orbis"].queue, 1);

    assert_eq!(counts["elnath"].backlog_items, Some(0));
    assert!(counts["elnath"].backlog_available);
    assert_eq!(counts["elnath"].queue, 0);

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_backlog_db_propagates_unavailable_with_partial_results() {
    let dir = crate::storage::tests::temp_root("project-counts-missing-db");
    let store = ThreadStore::open(&dir).unwrap();
    seed_threads(&store);

    let rows = sample_rows();
    let counts = compute_with_store(&dir, &rows, Some(&store));
    assert_eq!(counts["orbis"].daemon_threads, 2);
    assert_eq!(counts["orbis"].threads, 2);
    assert_eq!(counts["orbis"].queue, 1);
    assert_eq!(counts["orbis"].backlog_items, None);
    assert!(!counts["orbis"].backlog_available);
    assert_eq!(
        counts["orbis"].backlog_error,
        Some(BACKLOG_UNAVAILABLE_CODE)
    );

    assert_eq!(counts["elnath"].daemon_threads, 1);
    assert_eq!(counts["elnath"].threads, 1);
    assert_eq!(counts["elnath"].queue, 0);
    assert_eq!(counts["elnath"].backlog_items, None);
    assert!(!counts["elnath"].backlog_available);

    let serialized = serde_json::to_value(&counts["orbis"]).unwrap();
    assert!(serialized["backlog_items"].is_null());
    assert_eq!(serialized["backlog_available"], false);
    assert_eq!(serialized["backlog_error"], BACKLOG_UNAVAILABLE_CODE);

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn corrupt_backlog_db_propagates_unavailable_with_partial_results() {
    let dir = crate::storage::tests::temp_root("project-counts-corrupt-db");
    let store = ThreadStore::open(&dir).unwrap();
    seed_threads(&store);
    std::fs::write(dir.join("backlog.sqlite3"), b"not a valid sqlite database").unwrap();

    let rows = sample_rows();
    let counts = compute_with_store(&dir, &rows, Some(&store));
    assert_eq!(counts["orbis"].daemon_threads, 2);
    assert_eq!(counts["orbis"].threads, 2);
    assert_eq!(counts["orbis"].queue, 1);
    assert_eq!(counts["orbis"].backlog_items, None);
    assert!(!counts["orbis"].backlog_available);
    assert_eq!(
        counts["orbis"].backlog_error,
        Some(BACKLOG_UNAVAILABLE_CODE)
    );

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn locked_backlog_db_propagates_unavailable_then_recovers() {
    let dir = crate::storage::tests::temp_root("project-counts-locked-db");
    let store = ThreadStore::open(&dir).unwrap();
    seed_threads(&store);

    let mut ledger = Ledger::open(&dir).unwrap();
    ledger
        .upsert(&crate::backlog::Entry {
            repo: "AriJaeKim/orbis".into(),
            title: "Locked backlog item".into(),
            priority: Some("P1".into()),
            status: Some("todo".into()),
            owner: None,
            source: Some("test".into()),
            branch: None,
            worktree: None,
            pr_number: None,
            head_sha: None,
            notes: None,
            ..Default::default()
        })
        .unwrap();
    drop(ledger);

    let locker = rusqlite::Connection::open(dir.join("backlog.sqlite3")).unwrap();
    locker
        .execute_batch("PRAGMA journal_mode = DELETE; BEGIN EXCLUSIVE;")
        .unwrap();

    let rows = sample_rows();
    let locked_counts = compute_with_store(&dir, &rows, Some(&store));
    assert_eq!(locked_counts["orbis"].daemon_threads, 2);
    assert_eq!(locked_counts["orbis"].threads, 2);
    assert_eq!(locked_counts["orbis"].queue, 1);
    assert_eq!(locked_counts["orbis"].backlog_items, None);
    assert!(!locked_counts["orbis"].backlog_available);
    assert_eq!(
        locked_counts["orbis"].backlog_error,
        Some(BACKLOG_UNAVAILABLE_CODE)
    );

    locker.execute_batch("ROLLBACK;").unwrap();
    drop(locker);

    let recovered = compute_with_store(&dir, &rows, Some(&store));
    assert!(recovered["orbis"].backlog_available);
    assert_eq!(recovered["orbis"].backlog_items, Some(1));
    assert_eq!(recovered["orbis"].backlog_error, None);
    assert_eq!(recovered["orbis"].queue, 2);

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn releases_thread_store_mutex_before_backlog_read_and_allows_concurrent_access() {
    let dir = crate::storage::tests::temp_root("project-counts-concurrency");
    let store = ThreadStore::open(&dir).unwrap();
    seed_threads(&store);
    let store_mutex = Arc::new(Mutex::new(store));
    let rows = sample_rows();

    // 1. Deterministic proof: mutex is unlocked while backlog reader executes.
    let lock_was_free = Arc::new(AtomicBool::new(false));
    let lock_probe = Arc::clone(&store_mutex);
    let flag = Arc::clone(&lock_was_free);
    let counts = compute_with_lock_and_reader(&dir, Some(&store_mutex), &rows, || {
        let guard = lock_probe.try_lock();
        flag.store(guard.is_ok(), Ordering::SeqCst);
        drop(guard);
        Err(BACKLOG_UNAVAILABLE_CODE)
    });
    assert!(
        lock_was_free.load(Ordering::SeqCst),
        "thread_store mutex must be released before opening backlog SQLite DB"
    );
    assert_eq!(counts["orbis"].daemon_threads, 2);
    assert_eq!(counts["orbis"].backlog_items, None);
    assert!(!counts["orbis"].backlog_available);

    // 2. Concurrent thread access while backlog read is in flight.
    let barrier = Arc::new(Barrier::new(2));
    let worker_mutex = Arc::clone(&store_mutex);
    let worker_barrier = Arc::clone(&barrier);
    let worker = std::thread::spawn(move || {
        worker_barrier.wait();
        let guard = worker_mutex.lock().unwrap();
        guard
            .create_thread(
                NewThread {
                    id: Some("thr_orbis_concurrent".into()),
                    title: "Concurrent Orbis thread".into(),
                    provider: "codex".into(),
                    model: "auto".into(),
                    project_id: Some("orbis".into()),
                },
                Utc::now(),
            )
            .unwrap();
    });

    let main_barrier = Arc::clone(&barrier);
    let _ = compute_with_lock_and_reader(&dir, Some(&store_mutex), &rows, || {
        main_barrier.wait();
        read_active_backlog_rows(&dir)
    });
    worker.join().unwrap();

    let after = compute_with_lock_and_reader(&dir, Some(&store_mutex), &rows, || {
        read_active_backlog_rows(&dir)
    });
    assert_eq!(after["orbis"].daemon_threads, 3);
    assert_eq!(after["orbis"].threads, 3);
    assert_eq!(after["orbis"].backlog_items, None);
    assert!(!after["orbis"].backlog_available);

    std::fs::remove_dir_all(dir).unwrap();
}

/// Move every file under `dir` out of the window in which a stamp is not trusted.
fn age_files(dir: &Path) {
    const SETTLED: std::time::Duration = std::time::Duration::from_secs(60);
    for entry in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
        if entry.file_type().unwrap().is_dir() {
            age_files(&entry.path());
        } else {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(entry.path())
                .unwrap();
            file.set_modified(std::time::SystemTime::now() - SETTLED)
                .unwrap();
        }
    }
}

#[test]
fn an_unchanged_second_count_reads_no_listed_thread_body() {
    let temp = crate::storage::tests::TempDir::new("project-counts-warm");
    let dir = temp.path();
    let store = ThreadStore::open(dir).unwrap();
    seed_threads(&store);
    age_files(dir);
    let mutex = Mutex::new(store.clone());
    let rows = sample_rows();
    let count = || compute_with_lock_and_reader(dir, Some(&mutex), &rows, || Ok(Vec::new()));
    let first = count();
    let cold = store.listed_bodies_read();
    assert!(cold > 0, "a cold count reads the records");
    assert_eq!(count(), first);
    assert_eq!(
        store.listed_bodies_read(),
        cold,
        "an unchanged count must reuse every row"
    );

    // A changed record is read again, and only that one.
    store
        .patch_thread(
            "thr_orbis_extra",
            crate::threads::ThreadPatch {
                archived: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    let before = store.listed_bodies_read();
    assert_ne!(count(), first);
    assert_eq!(store.listed_bodies_read(), before + 1);
}
