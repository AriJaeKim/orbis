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

fn thread(id: &str, title: &str, project: Option<&str>) -> ThreadMetadata {
    ThreadMetadata {
        id: id.into(),
        title: title.into(),
        project_id: project.map(Into::into),
        ..ThreadMetadata::default()
    }
}

fn backlog_row(id: &str, repo: &str, worktree: Option<&str>, title: &str) -> ActiveBacklogRow {
    ActiveBacklogRow {
        id: id.into(),
        title: title.into(),
        repo: repo.into(),
        worktree: worktree.map(Into::into),
    }
}

fn serialized(
    rows: &[Value],
    threads: &[ThreadMetadata],
    backlog: Result<Vec<ActiveBacklogRow>, &'static str>,
) -> String {
    serde_json::to_string(&compute_with_metadata(rows, Some(threads), None, backlog)).unwrap()
}

#[test]
fn duplicate_ids_and_leads_keep_the_first_project() {
    let rows = [
        json!({"id": "dup", "name": "Alpha one", "orchestrator_thread_id": "lead"}),
        json!({"id": "dup", "name": "Beta two", "orchestrator_thread_id": "lead-b"}),
        json!({"id": "other", "name": "Gamma three", "orchestrator_thread_id": "lead"}),
    ];
    let expected = |dup: usize, other: usize| {
        let count = |n| {
            format!(
                r#"{{"threads":{n},"queue":0,"daemon_threads":{n},"t3_thread_ids":[],"backlog_items":0,"backlog_available":true}}"#
            )
        };
        format!(r#"{{"dup":{},"other":{}}}"#, count(dup), count(other))
    };
    let check = |thread: ThreadMetadata, dup, other| {
        assert_eq!(
            serialized(&rows, &[thread], Ok(vec![])),
            expected(dup, other)
        );
    };
    // The first "dup" row takes the match. The last "dup" row supplies the output.
    check(thread("plain", "Plain", Some("dup")), 0, 0);
    check(thread("lead", "Lead", None), 0, 0);
    check(thread("lead-b", "Lead", None), 1, 0);
    // An explicit project ID outranks the lead of another project.
    check(thread("lead", "Lead", Some("other")), 0, 1);
    check(thread("lead-b", "Lead", Some("other")), 0, 1);
}

#[test]
fn stale_leads_archives_and_ambiguous_titles_serialize_unchanged() {
    let rows = [
        json!({"id": "alpha", "name": "Alpha", "orchestrator_thread_id": "lead",
            "threads": [{"id": "old"}, {"id": "lead"}]}),
        json!({"id": "beta", "name": "Beta", "mainThreadId": "old-lead"}),
    ];
    let archived = |id, project| ThreadMetadata {
        archived: true,
        ..thread(id, "Alpha", project)
    };
    let threads = [
        // A lead whose saved project is gone still counts for its lead project.
        thread("lead", "Lead", Some("gone")),
        // Any other thread with an unknown project never reaches title matching.
        thread("t-unknown", "Alpha", Some("gone")),
        thread("t-blank", "Alpha", Some("")),
        thread("t-title", "Beta fix", None),
        thread("t-both", "Alpha and Beta", None),
        thread("t-neither", "Unrelated", None),
        archived("old", Some("alpha")),
        archived("old-lead", None),
    ];
    assert_eq!(
        serialized(&rows, &threads, Ok(vec![])),
        concat!(
            r#"{"alpha":{"threads":1,"queue":0,"daemon_threads":1,"t3_thread_ids":[],"#,
            r#""inactive_thread_ids":["old"],"backlog_items":0,"backlog_available":true},"#,
            r#""beta":{"threads":1,"queue":0,"daemon_threads":1,"t3_thread_ids":[],"#,
            r#""inactive_thread_ids":["old-lead"],"backlog_items":0,"backlog_available":true}}"#
        )
    );
}

#[test]
fn backlog_collisions_dedupe_and_availability_serialize_unchanged() {
    let rows = [
        json!({"id": "alpha", "name": "Alpha", "matchTerms": ["shared"], "queue": [
            {"id": " m-1 ", "title": "Other"},
            {"id": "q-2", "title": " Manual Title "},
            {"id": "q-3", "title": "Alpha manual"},
            {"id": "m-2", "title": "Finished", "status": "done"}
        ]}),
        json!({"id": "beta", "name": "Beta", "matchTerms": ["shared"]}),
    ];
    let items = vec![
        // An ambiguous repo or worktree stops the search before the title.
        backlog_row("repo-both", "shared", None, "Alpha only"),
        backlog_row("tree-both", "", Some("/w/alpha/beta"), "Alpha only"),
        backlog_row("title-both", "unknown", None, "Alpha and Beta"),
        backlog_row("repo-one", "Org/Alpha", None, "Plain"),
        backlog_row("tree-one", "", Some("C:\\w\\Beta"), "Alpha"),
        backlog_row("title-one", "unknown", None, "Alpha fix"),
        // Manual entries are deduplicated by ID, then by title.
        backlog_row("m-1", "alpha", None, "Renamed"),
        backlog_row("dup-title", "alpha", None, "  MANUAL title "),
        backlog_row("dup-matched-title", "", None, " ALPHA Manual "),
        // A finished manual entry does not hide active work.
        backlog_row("m-2", "alpha", None, "Finished"),
    ];
    let expected = |alpha: &str, beta: &str| {
        let count = |tail| format!(r#"{{"threads":0,"queue":{tail}}}"#);
        format!(r#"{{"alpha":{},"beta":{}}}"#, count(alpha), count(beta))
    };
    let tail = r#""daemon_threads":0,"t3_thread_ids":[],"backlog_items""#;
    assert_eq!(
        serialized(&rows, &[], Ok(items)),
        expected(
            &format!(r#"6,{tail}:6,"backlog_available":true"#),
            &format!(r#"1,{tail}:1,"backlog_available":true"#),
        )
    );
    assert_eq!(
        serialized(&rows, &[], Ok(vec![])),
        expected(
            &format!(r#"3,{tail}:0,"backlog_available":true"#),
            &format!(r#"0,{tail}:0,"backlog_available":true"#),
        )
    );
    let unavailable =
        format!(r#"{tail}:null,"backlog_available":false,"backlog_error":"backlog_unavailable""#);
    assert_eq!(
        serialized(&rows, &[], Err(BACKLOG_UNAVAILABLE_CODE)),
        expected(&format!("3,{unavailable}"), &format!("0,{unavailable}"))
    );
}
