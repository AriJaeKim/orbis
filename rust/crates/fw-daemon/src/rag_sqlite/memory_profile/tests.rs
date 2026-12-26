use super::*;
use rusqlite::Connection;
use crate::rag_sqlite::{
    SQLITE_QUERY_DEADLINE_MS, open_readonly_sqlite, query_terms_native,
    tests::build_realistic_symbols_db,
};
use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

/// `soft_heap_limit` is process-wide: serialize the tests that change it.
static SOFT_HEAP_LIMIT_LOCK: Mutex<()> = Mutex::new(());
/// Symbol rows in the ranking fixture: enough for FTS5 ranking and the cache to matter.
const RANKING_FIXTURE_ROWS: usize = 1_500;
/// Whole-daemon RSS envelope targeted on smart glasses (see `headless_doctor`): under 15 MiB.
const SMART_GLASSES_RSS_ENVELOPE_BYTES: i64 = 15 * MIB;
/// Every top-k the prober accepts is clamped to this range; use the maximum.
const RANKING_TOP_K: usize = 32;

const ALL_TIERS: [SqliteMemoryTier; 3] = [
    SqliteMemoryTier::Desktop,
    SqliteMemoryTier::Mobile,
    SqliteMemoryTier::SmartGlasses,
];

#[derive(Debug, PartialEq, Eq)]
struct AppliedPragmas {
    query_only: i64,
    trusted_schema: bool,
    temp_store: i64,
    cache_size: i64,
    mmap_size: i64,
}

fn pragma_db(tag: &str) -> (PathBuf, PathBuf) {
    let dir = crate::storage::tests::temp_root(tag);
    let db_path = dir.join("pragma_check.sqlite3");
    let rw = Connection::open(&db_path).expect("create db");
    rw.execute_batch("CREATE TABLE kv(k TEXT PRIMARY KEY, v TEXT);")
        .expect("schema");
    drop(rw);
    (dir, db_path)
}

fn applied_pragmas(db_path: &Path, profile: SqliteMemoryProfile) -> AppliedPragmas {
    with_profile(profile, || {
        let deadline = Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS);
        let ro = open_readonly_sqlite(db_path, deadline).expect("open readonly");
        let int = |name: &str| -> i64 { ro.pragma_query_value(None, name, |r| r.get(0)).unwrap() };
        AppliedPragmas {
            query_only: int("query_only"),
            trusted_schema: int("trusted_schema") != 0,
            temp_store: int("temp_store"),
            cache_size: int("cache_size"),
            mmap_size: int("mmap_size"),
        }
    })
}

fn current_soft_heap_limit() -> i64 {
    Connection::open_in_memory()
        .unwrap()
        .pragma_query_value(None, "soft_heap_limit", |r| r.get(0))
        .unwrap()
}

#[test]
fn desktop_profile_is_byte_for_byte_the_original_connection_settings() {
    let desktop = SqliteMemoryProfile::for_device_tier(SqliteMemoryTier::Desktop);
    assert_eq!(desktop, DESKTOP_PROFILE);
    assert_eq!(desktop.cache_size_kib, -8_000);
    assert_eq!(desktop.mmap_bytes, 16 * 1024 * 1024);
    assert_eq!(desktop.temp_store, SqliteTempStore::Memory);
    assert_eq!(desktop.soft_heap_limit_bytes, None);
}

#[test]
fn open_readonly_sqlite_applies_exact_pragmas_for_each_device_tier() {
    let (dir, db_path) = pragma_db("fw-native-rag-sqlite-tier-pragmas");
    let mmap = |non_windows: i64| if cfg!(windows) { 0 } else { non_windows };
    let expected = [
        (SqliteMemoryTier::Desktop, 2, -8_000, mmap(16 * 1024 * 1024)),
        (SqliteMemoryTier::Mobile, 2, -2_048, mmap(4 * 1024 * 1024)),
        (SqliteMemoryTier::SmartGlasses, 1, -512, 0),
    ];
    for (tier, temp_store, cache_size, mmap_size) in expected {
        let applied = applied_pragmas(&db_path, SqliteMemoryProfile::for_device_tier(tier));
        assert_eq!(
            applied,
            AppliedPragmas {
                query_only: 1,
                trusted_schema: false,
                temp_store,
                cache_size,
                mmap_size,
            },
            "{tier:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn applying_a_connection_profile_never_changes_the_process_soft_heap_limit() {
    let _guard = SOFT_HEAP_LIMIT_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = current_soft_heap_limit();
    let (dir, db_path) = pragma_db("fw-native-rag-sqlite-tier-no-heap");
    for tier in ALL_TIERS {
        applied_pragmas(&db_path, SqliteMemoryProfile::for_device_tier(tier));
    }
    assert_eq!(current_soft_heap_limit(), before);
    // Desktop leaves the process-wide limit alone entirely.
    assert_eq!(
        DESKTOP_PROFILE.apply_process_soft_heap_limit().unwrap(),
        None
    );
    assert_eq!(current_soft_heap_limit(), before);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn constrained_tiers_set_a_process_wide_soft_heap_limit_sqlite_reports_back() {
    struct RestoreHeapLimit(i64);
    impl Drop for RestoreHeapLimit {
        fn drop(&mut self) {
            if let Ok(conn) = Connection::open_in_memory() {
                let _ = conn.pragma_update(None, "soft_heap_limit", self.0);
            }
        }
    }
    let _guard = SOFT_HEAP_LIMIT_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = current_soft_heap_limit();
    let restore_guard = RestoreHeapLimit(before);
    for (tier, limit) in [
        (SqliteMemoryTier::Mobile, 16 * 1024 * 1024),
        (SqliteMemoryTier::SmartGlasses, 4 * 1024 * 1024),
    ] {
        let profile = SqliteMemoryProfile::for_device_tier(tier);
        assert_eq!(
            profile.apply_process_soft_heap_limit().unwrap(),
            Some(limit)
        );
        // Process-wide: an unrelated, freshly opened connection sees the same limit.
        assert_eq!(current_soft_heap_limit(), limit, "{tier:?}");
    }
    drop(restore_guard);
    assert_eq!(current_soft_heap_limit(), before);
}

#[test]
fn smart_glasses_sqlite_budget_fits_inside_the_rss_envelope() {
    let glasses = SqliteMemoryProfile::for_device_tier(SqliteMemoryTier::SmartGlasses);
    let heap = glasses
        .soft_heap_limit_bytes
        .expect("smart glasses sets a heap limit");
    let cache_bytes = -glasses.cache_size_kib * KIB;
    assert!(heap < SMART_GLASSES_RSS_ENVELOPE_BYTES);
    assert!(
        cache_bytes < heap,
        "per-connection cache must fit under the heap limit"
    );
    assert_eq!(glasses.effective_mmap_bytes(), 0);
    assert_eq!(glasses.temp_store, SqliteTempStore::File);
    let mobile = SqliteMemoryProfile::for_device_tier(SqliteMemoryTier::Mobile);
    assert!(mobile.soft_heap_limit_bytes > glasses.soft_heap_limit_bytes);
    assert!(mobile.cache_size_kib < glasses.cache_size_kib); // larger negative = more KiB
    assert!(DESKTOP_PROFILE.cache_size_kib < mobile.cache_size_kib);
}

#[test]
fn ranked_rag_results_are_identical_across_device_tiers() {
    let dir = crate::storage::tests::temp_root("fw-native-rag-sqlite-tier-ranking");
    let db_path = dir.join("symbols.sqlite3");
    let fixture = crate::rag_indexer::Fixture::new();
    build_realistic_symbols_db(&db_path, RANKING_FIXTURE_ROWS, &fixture.0);

    for query in [
        vec!["enforce_token_budget".to_owned()],
        vec!["process_worker_task".to_owned()],
        vec![
            "queue".to_owned(),
            "dispatch".to_owned(),
            "batch".to_owned(),
        ],
    ] {
        let ranked = |tier| {
            with_profile(SqliteMemoryProfile::for_device_tier(tier), || {
                query_terms_native(&db_path, None, &query, RANKING_TOP_K).expect("query")
            })
        };
        let desktop = ranked(SqliteMemoryTier::Desktop);
        assert!(!desktop.is_empty(), "{query:?} must hit the fixture");
        for tier in [SqliteMemoryTier::Mobile, SqliteMemoryTier::SmartGlasses] {
            assert_eq!(
                ranked(tier),
                desktop,
                "{tier:?} ranking for {query:?} must match desktop"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tier_resolution_prefers_env_override_then_rag_policy_then_desktop() {
    for (raw, tier) in [
        ("desktop", SqliteMemoryTier::Desktop),
        ("Workstation", SqliteMemoryTier::Desktop),
        ("mobile", SqliteMemoryTier::Mobile),
        (" phone ", SqliteMemoryTier::Mobile),
        ("smart_glasses", SqliteMemoryTier::SmartGlasses),
        ("thin_wearable", SqliteMemoryTier::SmartGlasses),
    ] {
        assert_eq!(SqliteMemoryTier::parse(raw), Some(tier), "{raw}");
    }
    assert_eq!(SqliteMemoryTier::parse("toaster"), None);
    assert_eq!(
        SqliteMemoryTier::from(DeviceTier::Desktop),
        SqliteMemoryTier::Desktop
    );
    assert_eq!(
        SqliteMemoryTier::from(DeviceTier::ThinWearable),
        SqliteMemoryTier::SmartGlasses
    );

    let dir = crate::storage::tests::temp_root("fw-native-rag-sqlite-tier-resolve");
    // No policy file: desktop.
    assert_eq!(resolve_tier(&dir, None), SqliteMemoryTier::Desktop);
    std::fs::write(
        dir.join("rag-policy.json"),
        r#"{"schema_version":1,"device_tier":"thin_wearable"}"#,
    )
    .unwrap();
    assert_eq!(resolve_tier(&dir, None), SqliteMemoryTier::SmartGlasses);
    // A valid env override wins; an invalid one falls back to the policy.
    assert_eq!(resolve_tier(&dir, Some("mobile")), SqliteMemoryTier::Mobile);
    assert_eq!(
        resolve_tier(&dir, Some("bogus")),
        SqliteMemoryTier::SmartGlasses
    );
    // A corrupt policy fails safe to desktop.
    std::fs::write(dir.join("rag-policy.json"), "{not json").unwrap();
    assert_eq!(resolve_tier(&dir, None), SqliteMemoryTier::Desktop);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn statement_cache_is_bounded_per_tier() {
    let caps = ALL_TIERS.map(|t| SqliteMemoryProfile::for_device_tier(t).statement_cache_capacity);
    assert_eq!(caps, [16, 8, 4]);
}

#[test]
fn reused_statements_match_a_fresh_reader_across_commits_and_schema_changes() {
    use crate::rag_sqlite::reader;
    let dir = crate::storage::tests::temp_root("rag-statement-cache");
    let db_path = dir.join("symbols.sqlite3");
    let fixture = crate::rag_indexer::Fixture::new();
    build_realistic_symbols_db(&db_path, 200, &fixture.0);
    let ask = |query: &[String]| {
        let hits = query_terms_native(&db_path, None, query, RANKING_TOP_K).expect("query");
        format!("{hits:?}")
    };
    // An empty pool makes every reader, and so every statement, new.
    let fresh = |query: &[String]| {
        reader::FIXTURE_POOL.set(Some(Default::default()));
        ask(query)
    };
    let queries = [
        vec!["process_worker_task".to_owned()],
        vec!["queue".to_owned(), "dispatch".to_owned(), "batch".to_owned()],
    ];
    let check = |stage: &str| {
        let expected = queries.each_ref().map(|q| fresh(q));
        assert!(expected.iter().all(|hits| hits != "[]"), "{stage}: queries must match rows");
        reader::FIXTURE_POOL.set(Some(Default::default()));
        // More rounds than the smallest cache holds, alternating the bound values.
        for round in 0..6 {
            for (query, expected) in queries.iter().zip(&expected) {
                assert_eq!(&ask(query), expected, "{stage}, round {round}");
            }
        }
    };
    check("initial");
    let writer = Connection::open(&db_path).unwrap();
    writer.execute_batch("PRAGMA journal_mode=WAL; DELETE FROM symbols WHERE rowid % 2 = 0;").unwrap();
    check("after a commit");
    writer.execute_batch("CREATE INDEX extra_index ON symbols(name); ALTER TABLE symbols ADD COLUMN extra;").unwrap();
    check("after a schema change");
    reader::FIXTURE_POOL.take();
    drop(writer);
    let _ = std::fs::remove_dir_all(dir);
}
