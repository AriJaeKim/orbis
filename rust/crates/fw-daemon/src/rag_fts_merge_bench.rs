//! FTS5 symbol-index refresh benchmark: full rebuild vs incremental delta + `'merge'`.
//!
//! Real SQLite FTS5 on disk, the live `symbols_fts` column layout, and a deterministic
//! reindex delta (renamed symbols in changed files plus new symbols). Both strategies must
//! answer every symbol query with identical rowids and BM25 ranks; latency and index size
//! are measured and printed. Run with numbers:
//! `cargo test --release -p fw-daemon rag_fts_merge_bench -- --nocapture`.
use crate::storage::tests::TempDir;
use rusqlite::{Connection, params};
use std::{
    path::Path,
    time::{Duration, Instant},
};

/// Symbols in the base index (a mid-sized multi-repo checkout).
const BASE_SYMBOLS: usize = 20_000;
/// One symbol in this many is renamed by the reindex delta (10%).
const RENAME_EVERY: usize = 10;
/// Brand-new symbols added by the delta (5% of the base).
const ADDED_SYMBOLS: usize = 1_000;
/// Pages of work per `'merge'` call; SQLite's documented example value.
const MERGE_PAGES_PER_STEP: i64 = 500;
/// Upper bound on `'merge'` calls; reaching it means merge never converged.
const MAX_MERGE_STEPS: usize = 10_000;
/// SQLite: a `'merge'` call that changed fewer rows than this did no work.
const MERGE_IDLE_CHANGES: u64 = 2;
/// `usermerge`: SQLite's minimum (default 4). A small reindex delta leaves fewer than 4
/// segments per level, so the default would make every `'merge'` call a no-op.
const MIN_SEGMENTS_PER_MERGE: i64 = 2;
/// Timed repetitions per strategy; the median is reported.
const REPEATS: usize = 3;
/// Rows each parity query compares (the live probe's candidate window is smaller).
const PARITY_LIMIT: usize = 50;
/// Times each query is run when measuring query latency.
const QUERY_LOOPS: usize = 20;
/// Module directories symbol paths spread over; prime, so they never align with the
/// verb/noun cycles.
const PATH_MODULES: usize = 97;
/// Batch labels in doc summaries; prime for the same reason.
const DOC_BATCHES: usize = 13;
/// Which renamed symbol (counted in renames) the parity and stale-name probes use.
const RENAMED_PROBE: usize = 3;
/// Which added symbol the parity probe uses.
const ADDED_PROBE: usize = 7;

const FTS_SCHEMA: &str =
    "CREATE VIRTUAL TABLE symbols_fts USING fts5(name, signature, doc_summary, path);";
const VERBS: [&str; 8] = [
    "dispatch", "resolve", "encode", "flush", "probe", "merge", "parse", "route",
];
const NOUNS: [&str; 8] = [
    "route", "token", "chunk", "ledger", "vector", "session", "receipt", "hook",
];

type Row = (i64, String, String, String, String);

fn row(id: usize, generation: &str) -> Row {
    let (verb, noun) = (
        VERBS[id % VERBS.len()],
        NOUNS[(id / VERBS.len()) % NOUNS.len()],
    );
    let name = format!("{verb}_{noun}_{generation}{id}");
    let path = format!("rust/crates/mod{}/src/{noun}.rs", id % PATH_MODULES);
    let sig = format!("pub fn {name}(ctx: &Context) -> Result<{noun}>");
    let doc = format!("{verb} the {noun} for batch {}", id % DOC_BATCHES);
    (id as i64 + 1, name, sig, doc, path)
}

fn base_rows() -> Vec<Row> {
    (0..BASE_SYMBOLS).map(|i| row(i, "v")).collect()
}

fn renamed(i: usize) -> Row {
    row(i, "w")
}

fn added_rows() -> Vec<Row> {
    (BASE_SYMBOLS..BASE_SYMBOLS + ADDED_SYMBOLS)
        .map(|i| row(i, "n"))
        .collect()
}

fn final_rows() -> Vec<Row> {
    let mut rows: Vec<Row> = (0..BASE_SYMBOLS)
        .map(|i| {
            if i % RENAME_EVERY == 0 {
                renamed(i)
            } else {
                row(i, "v")
            }
        })
        .collect();
    rows.extend(added_rows());
    rows
}

fn open(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
        .unwrap();
    conn
}

fn insert_all(conn: &Connection, rows: &[Row]) {
    let tx = conn.unchecked_transaction().unwrap();
    let mut stmt = tx
        .prepare("INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path) VALUES (?1,?2,?3,?4,?5)")
        .unwrap();
    for (id, name, sig, doc, path) in rows {
        stmt.execute(params![id, name, sig, doc, path]).unwrap();
    }
    drop(stmt);
    tx.commit().unwrap();
}

fn optimize(conn: &Connection) {
    conn.execute(
        "INSERT INTO symbols_fts(symbols_fts) VALUES('optimize')",
        [],
    )
    .unwrap();
}

/// A freshly rebuilt base index: one segment, as the indexer leaves it.
fn build_base(path: &Path) -> Connection {
    let conn = open(path);
    conn.execute_batch(FTS_SCHEMA).unwrap();
    insert_all(&conn, &base_rows());
    optimize(&conn);
    conn
}

/// Strategy A: drop the index and bulk-load the full final symbol set.
fn full_rebuild(conn: &Connection) {
    conn.execute_batch(&format!("DROP TABLE symbols_fts; {FTS_SCHEMA}"))
        .unwrap();
    insert_all(conn, &final_rows());
    optimize(conn);
}

/// Strategy B, step 1: apply only the delta (delete+reinsert renamed rows, insert new).
fn apply_delta(conn: &Connection) {
    let tx = conn.unchecked_transaction().unwrap();
    for i in (0..BASE_SYMBOLS).step_by(RENAME_EVERY) {
        let (id, name, sig, doc, path) = renamed(i);
        tx.execute("DELETE FROM symbols_fts WHERE rowid = ?1", [id])
            .unwrap();
        tx.execute(
            "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path) VALUES (?1,?2,?3,?4,?5)",
            params![id, name, sig, doc, path],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    insert_all(conn, &added_rows());
}

/// Strategy B, step 2: incremental `'merge'` until SQLite reports no work. Returns steps.
fn merge_until_idle(conn: &Connection) -> usize {
    conn.execute(
        "INSERT INTO symbols_fts(symbols_fts, rank) VALUES('usermerge', ?1)",
        [MIN_SEGMENTS_PER_MERGE],
    )
    .unwrap();
    for step in 1..=MAX_MERGE_STEPS {
        let before = conn.total_changes();
        conn.execute(
            "INSERT INTO symbols_fts(symbols_fts, rank) VALUES('merge', ?1)",
            [MERGE_PAGES_PER_STEP],
        )
        .unwrap();
        if conn.total_changes() - before < MERGE_IDLE_CHANGES {
            return step;
        }
    }
    panic!("'merge' did not converge within {MAX_MERGE_STEPS} steps");
}

fn index_bytes(conn: &Connection) -> i64 {
    conn.query_row("SELECT sum(length(block)) FROM symbols_fts_data", [], |r| {
        r.get(0)
    })
    .unwrap()
}

fn search(conn: &Connection, query: &str) -> Vec<(i64, f64)> {
    let mut stmt = conn
        .prepare(
            "SELECT rowid, rank FROM symbols_fts WHERE symbols_fts MATCH ?1
             ORDER BY rank, rowid LIMIT ?2",
        )
        .unwrap();
    stmt.query_map(params![query, PARITY_LIMIT as i64], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

/// Exact-name, renamed, added, prefix and multi-term symbol queries.
fn parity_queries() -> Vec<String> {
    let quoted = |r: Row| format!("name:\"{}\"", r.1);
    vec![
        quoted(row(1, "v")),
        quoted(renamed(RENAME_EVERY * RENAMED_PROBE)),
        quoted(added_rows().remove(ADDED_PROBE)),
        "name:dispatch_route*".into(),
        "resolve AND ledger".into(),
        "signature:receipt".into(),
        "doc_summary:flush".into(),
        "path:mod42".into(),
    ]
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

fn query_latency(conn: &Connection, queries: &[String]) -> Duration {
    let started = Instant::now();
    for _ in 0..QUERY_LOOPS {
        for q in queries {
            std::hint::black_box(search(conn, q));
        }
    }
    started.elapsed() / (QUERY_LOOPS * queries.len()) as u32
}

#[test]
fn incremental_merge_matches_full_rebuild_hits_and_reports_cost() {
    // Declared first so it drops last: connections close before the ~45 MiB of databases go.
    let root = TempDir::new("fts-merge-bench");
    let queries = parity_queries();
    let (mut rebuild_t, mut delta_t, mut merge_t, mut steps) = (vec![], vec![], vec![], 0);
    let (mut rebuild_db, mut merged_db, mut unmerged_bytes) = (None, None, 0);
    for rep in 0..REPEATS {
        let a = build_base(&root.path().join(format!("rebuild-{rep}.sqlite3")));
        let started = Instant::now();
        full_rebuild(&a);
        rebuild_t.push(started.elapsed());

        let b = build_base(&root.path().join(format!("merge-{rep}.sqlite3")));
        let started = Instant::now();
        apply_delta(&b);
        delta_t.push(started.elapsed());
        unmerged_bytes = index_bytes(&b);
        let started = Instant::now();
        steps = merge_until_idle(&b);
        merge_t.push(started.elapsed());
        (rebuild_db, merged_db) = (Some(a), Some(b));
    }
    let (a, b) = (rebuild_db.unwrap(), merged_db.unwrap());

    for q in &queries {
        let (full, inc) = (search(&a, q), search(&b, q));
        assert!(!full.is_empty(), "{q}: query must hit the fixture");
        assert_eq!(
            full, inc,
            "{q}: incremental merge must match full rebuild exactly"
        );
    }
    // Renamed symbols are findable under the new name only; stale names are gone.
    let probe = RENAME_EVERY * RENAMED_PROBE;
    assert_eq!(
        search(&b, &format!("name:\"{}\"", renamed(probe).1))[0].0,
        probe as i64 + 1
    );
    assert!(search(&b, &format!("name:\"{}\"", row(probe, "v").1)).is_empty());
    let total: i64 = b
        .query_row("SELECT count(*) FROM symbols_fts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total as usize, BASE_SYMBOLS + ADDED_SYMBOLS);

    let (rebuild_bytes, merged_bytes) = (index_bytes(&a), index_bytes(&b));
    assert!(
        merged_bytes < unmerged_bytes,
        "merge must reclaim the delta segments and tombstones"
    );
    let (q_full, q_inc) = (query_latency(&a, &queries), query_latency(&b, &queries));
    // Median of paired per-run totals, not the sum of two independent medians.
    let incremental = median(delta_t.iter().zip(&merge_t).map(|(d, m)| *d + *m).collect());
    println!(
        "fts5 merge bench: base={BASE_SYMBOLS} renamed={} added={ADDED_SYMBOLS} repeats={REPEATS}\n\
         full_rebuild_ms={:.2} incremental_ms={:.2} (delta={:.2} merge={:.2}, steps={steps})\n\
         index_bytes rebuild={rebuild_bytes} unmerged={unmerged_bytes} merged={merged_bytes}\n\
         query_us rebuild={:.1} merged={:.1} parity_queries={} (exact rowid+rank match)",
        BASE_SYMBOLS / RENAME_EVERY,
        median(rebuild_t).as_secs_f64() * 1e3,
        incremental.as_secs_f64() * 1e3,
        median(delta_t).as_secs_f64() * 1e3,
        median(merge_t).as_secs_f64() * 1e3,
        q_full.as_secs_f64() * 1e6,
        q_inc.as_secs_f64() * 1e6,
        queries.len(),
    );
}
