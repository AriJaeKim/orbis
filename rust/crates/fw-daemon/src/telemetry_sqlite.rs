//! Optional local timing data. The writer accepts only numeric identifiers,
//! closed operation names and measurements. Never pass payloads or error strings.
use std::{
    collections::BTreeSet,
    path::Path,
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::sqlite_pool::{self, Durability};
use rusqlite::{Connection, OpenFlags, Result, params};

const MAX_SPANS: i64 = 100_000;
const CAPACITY: usize = 256;
/// Heartbeats that may wait for the writer thread before new ones are dropped.
const QUEUED_HEARTBEATS: usize = 128;
/// How long the writer collects heartbeats into one commit.
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const DAY_MS: i64 = 86_400_000;
/// Width of one rollup bucket.
const BUCKET_MS: i64 = 10_000;
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS spans (
 trace INTEGER NOT NULL, id INTEGER NOT NULL, parent INTEGER,
 op TEXT NOT NULL CHECK(op IN ('heartbeat','poll','meter','model')),
 provider INTEGER NOT NULL, model INTEGER NOT NULL,
 start_ms INTEGER NOT NULL CHECK(start_ms>=0), duration_ms INTEGER NOT NULL,
 failed INTEGER NOT NULL CHECK(failed IN (0,1)), tokens INTEGER NOT NULL,
 PRIMARY KEY(trace,id)
) STRICT;
CREATE INDEX IF NOT EXISTS spans_time ON spans(start_ms);
CREATE TABLE IF NOT EXISTS rollups (
 bucket_ms INTEGER NOT NULL, op TEXT NOT NULL, provider INTEGER NOT NULL,
 count INTEGER NOT NULL, errors INTEGER NOT NULL, p50 INTEGER NOT NULL,
 p95 INTEGER NOT NULL, max_ms INTEGER NOT NULL, tokens INTEGER NOT NULL,
 PRIMARY KEY(bucket_ms,op,provider)
) STRICT;";

#[derive(Clone, Copy)]
pub enum Operation {
    Heartbeat,
    Poll,
    Meter,
    Model,
}

#[derive(Clone, Copy)]
pub struct Span {
    pub trace: i64,
    pub id: i64,
    pub parent: Option<i64>,
    pub op: Operation,
    pub provider: u32,
    pub model: u32,
    pub start_ms: i64,
    pub duration_ms: u32,
    pub failed: bool,
    pub tokens: u32,
}

pub struct Store {
    db: Connection,
    pending: Vec<Span>,
    estimated_rows: i64,
}

/// Hands heartbeats to a writer thread, so a slow or locked database never delays one.
pub(crate) struct Recorder {
    queue: Option<SyncSender<[Span; 2]>>,
    writer: Option<JoinHandle<()>>,
}

impl Recorder {
    fn start(store: Store) -> Option<Self> {
        let (queue, heartbeats) = sync_channel(QUEUED_HEARTBEATS);
        let writer = std::thread::Builder::new()
            .name("local-trace".into())
            .spawn(move || store.write_from(&heartbeats))
            .ok()?;
        Some(Self { queue: Some(queue), writer: Some(writer) })
    }

    pub(crate) fn record_heartbeat(&self, elapsed: Duration, poll: Duration, failed: bool) {
        if let (Some(queue), Some(spans)) = (&self.queue, heartbeat_spans(elapsed, poll, failed)) {
            // Losing a sample is better than delaying a heartbeat.
            let _ = queue.try_send(spans);
        }
    }
}

impl Drop for Recorder {
    /// Commit what is queued.
    fn drop(&mut self) {
        drop(self.queue.take());
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

fn heartbeat_spans(elapsed: Duration, poll: Duration, failed: bool) -> Option<[Span; 2]> {
    let random = getrandom::u64().ok()?;
    let duration_ms = u32::try_from(elapsed.as_millis()).unwrap_or(u32::MAX);
    let span = Span {
        trace: (random >> 1) as i64,
        id: 1,
        parent: None,
        op: Operation::Heartbeat,
        provider: 0,
        model: 0,
        start_ms: chrono::Utc::now().timestamp_millis() - i64::from(duration_ms),
        duration_ms,
        failed,
        tokens: 0,
    };
    let child = Span {
        id: 2,
        parent: Some(1),
        op: Operation::Poll,
        duration_ms: u32::try_from(poll.as_millis()).unwrap_or(u32::MAX),
        ..span
    };
    Some([span, child])
}

impl Store {
    pub(crate) fn from_env(dir: &Path) -> Option<Recorder> {
        if !fw_core::env_bool::enabled("ORBIS_LOCAL_TRACE") {
            return None;
        }
        Recorder::start(Self::open(dir).ok()?)
    }

    fn write_from(mut self, heartbeats: &Receiver<[Span; 2]>) {
        while let Ok(mut spans) = heartbeats.recv() {
            let due = Instant::now() + FLUSH_INTERVAL;
            loop {
                for span in spans {
                    let _ = self.record(span);
                }
                match heartbeats.recv_timeout(due.saturating_duration_since(Instant::now())) {
                    Ok(more) => spans = more,
                    Err(_) => break,
                }
            }
            // A failed write keeps the bounded batch for the next heartbeat.
            let _ = self.flush();
        }
    }

    pub fn open(dir: &Path) -> Result<Self> {
        if dir.to_string_lossy().starts_with(r"\\")
            || dir.to_string_lossy().starts_with("//")
            || crate::storage::verify_dir_no_reparse(dir).is_err()
        {
            return Err(rusqlite::Error::InvalidPath(dir.into()));
        }
        let path = dir.join("telemetry.sqlite");
        for suffix in ["", "-wal", "-shm", "-journal"] {
            if crate::storage::regular_exists_no_follow(
                &dir.join(format!("telemetry.sqlite{suffix}")),
            )
            .is_err()
            {
                return Err(rusqlite::Error::InvalidPath(path));
            }
        }
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        sqlite_pool::configure(&db, sqlite_pool::MIN_BUSY_TIMEOUT, Durability::Relaxed)?;
        sqlite_pool::enable_wal(&db, sqlite_pool::MIN_BUSY_TIMEOUT)?;
        let mut store = Self {
            db,
            pending: Vec::with_capacity(CAPACITY),
            estimated_rows: 0,
        };
        let tx = sqlite_pool::write_transaction(&mut store.db, 0)?;
        tx.execute_batch(SCHEMA)?;
        let estimated_rows: i64 = tx.query_row("SELECT count(*) FROM spans", [], |r| r.get(0))?;
        tx.commit()?;
        store.estimated_rows = estimated_rows;
        Ok(store)
    }

    pub fn record(&mut self, span: Span) -> Result<()> {
        if span.start_ms < 0 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        if self.pending.len() == CAPACITY {
            self.flush()?;
        }
        self.pending.push(span);
        Ok(())
    }

    /// Commit a batch atomically. Recompute touched buckets over all retained
    /// observations, including previous flushes and out-of-order arrivals.
    pub fn flush(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let tx = sqlite_pool::write_transaction(&mut self.db, 0)?;
        let mut buckets = BTreeSet::new();
        let mut inserted: i64 = 0;
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO spans VALUES (?,?,?,?,?,?,?,?,?,?) ON CONFLICT(trace,id) DO NOTHING",
            )?;
            for s in &self.pending {
                let op = match s.op {
                    Operation::Heartbeat => "heartbeat",
                    Operation::Poll => "poll",
                    Operation::Meter => "meter",
                    Operation::Model => "model",
                };
                inserted += insert.execute(params![
                    s.trace,
                    s.id,
                    s.parent,
                    op,
                    s.provider,
                    s.model,
                    s.start_ms,
                    s.duration_ms,
                    s.failed,
                    s.tokens
                ])? as i64;
                buckets.insert(s.start_ms / BUCKET_MS * BUCKET_MS);
            }
        }
        // Keep 24h relative to the earlier of wall-clock now and the newest event
        // so a single future-dated clock glitch can never permanently prune later spans.
        let now_ms = chrono::Utc::now().timestamp_millis();
        let latest: i64 = tx
            .prepare_cached("SELECT max(start_ms) FROM spans")?
            .query_row([], |r| r.get(0))?;
        let anchor = latest.min(now_ms);
        let cutoff = anchor / BUCKET_MS * BUCKET_MS - DAY_MS + BUCKET_MS;
        let expired = tx
            .prepare_cached("DELETE FROM spans WHERE start_ms < ?")?
            .execute([cutoff])? as i64;
        tx.prepare_cached("DELETE FROM rollups WHERE bucket_ms < ?")?
            .execute([cutoff])?;
        let mut next_rows = self
            .estimated_rows
            .saturating_add(inserted)
            .saturating_sub(expired);
        if next_rows > MAX_SPANS {
            let mut pruned: i64 = 0;
            {
                let mut prune = tx.prepare_cached(
                    "DELETE FROM spans WHERE (start_ms,rowid) <=
                    (SELECT start_ms,rowid FROM spans ORDER BY start_ms DESC,rowid DESC LIMIT 1 OFFSET ?1)
                    RETURNING start_ms/10000*10000",
                )?;
                for bucket in prune.query_map([MAX_SPANS], |r| r.get::<_, i64>(0))? {
                    buckets.insert(bucket?);
                    pruned += 1;
                }
            }
            next_rows = next_rows.saturating_sub(pruned).min(MAX_SPANS);
        }
        // Both statements must be finalized before the commit.
        {
            let mut clear = tx.prepare_cached("DELETE FROM rollups WHERE bucket_ms=?")?;
            // Nearest-rank percentiles. Use inclusive upper bound to avoid overflow.
            let mut refresh = tx.prepare_cached(
                "INSERT INTO rollups
                SELECT ?1,op,provider,count(*),sum(failed),
                  max(duration_ms) FILTER (WHERE rank=(n+1)/2),
                  max(duration_ms) FILTER (WHERE rank=(95*n+99)/100),
                  max(duration_ms),sum(tokens)
                FROM (SELECT *,row_number() OVER w AS rank,
                       count(*) OVER (PARTITION BY op,provider) AS n
                      FROM spans WHERE start_ms BETWEEN ?1 AND ?2
                      WINDOW w AS (PARTITION BY op,provider ORDER BY duration_ms))
                GROUP BY op,provider",
            )?;
            for bucket in buckets {
                clear.execute([bucket])?;
                refresh.execute([bucket, bucket.saturating_add(BUCKET_MS - 1)])?;
            }
        }
        tx.commit()?;
        self.estimated_rows = next_rows;
        self.pending.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(id: i64) -> Span {
        Span {
            trace: 42,
            id,
            parent: None,
            op: Operation::Poll,
            provider: 7,
            model: 2,
            start_ms: 9999,
            duration_ms: id as u32,
            failed: id == 1,
            tokens: 3,
        }
    }

    fn store() -> Store {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        Store {
            db,
            pending: Vec::new(),
            estimated_rows: 0,
        }
    }

    fn count(s: &Store, table: &str) -> i64 {
        s.db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn cap_keeps_newest_ties_and_refreshes_pruned_buckets() {
        let mut s = store();
        s.db.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i < ?1)
             INSERT INTO spans SELECT 42,i,NULL,'poll',7,2,9999,1,0,3 FROM n",
            [MAX_SPANS - 2],
        ).unwrap();
        s.estimated_rows = count(&s, "spans");
        for id in MAX_SPANS - 1..=MAX_SPANS + 2 {
            let mut event = span(id);
            event.start_ms = 10000;
            s.record(event).unwrap();
            s.flush().unwrap();
            let bounds = s.db.query_row("SELECT count(*),min(id),max(id) FROM spans", [], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
            }).unwrap();
            let kept = id.min(MAX_SPANS);
            assert_eq!(bounds, (kept, id - kept + 1, id));
            if id > MAX_SPANS {
                let n: i64 = s.db.query_row("SELECT count FROM rollups WHERE bucket_ms=0", [], |r| r.get(0)).unwrap();
                assert_eq!(n, MAX_SPANS - 2 - (id - MAX_SPANS));
            }
        }
    }

    #[test]
    fn flush_rejects_external_upgrade_without_losing_the_pending_batch() {
        let dir = crate::storage::tests::TempDir::new("fw-trace-upgrade");
        let mut store = Store::open(dir.path()).unwrap();
        store.record(span(1)).unwrap();
        let other = Connection::open(dir.path().join("telemetry.sqlite")).unwrap();
        other.pragma_update(None, "user_version", 1).unwrap();
        use crate::db_maintenance::store_migration::MigrationError;
        let err = store.flush().unwrap_err();
        let rusqlite::Error::FromSqlConversionFailure(_, _, cause) = err else {
            panic!("unexpected flush error: {err}");
        };
        assert!(matches!(
            cause.downcast_ref::<MigrationError>(),
            Some(MigrationError::SchemaVersionTooNew { found: 1, supported: 0 })
        ));
        assert!(store.db.is_autocommit());
        assert_eq!(store.pending.len(), 1);
        assert_eq!(count(&store, "spans"), 0);
        assert_eq!(count(&store, "rollups"), 0);
        let version: i64 = other.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(version, 1);
    }

    #[test]
    fn wal_and_private_schema() {
        let path = std::env::temp_dir().join(format!("fw-trace-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&path).unwrap();
        let mut s = Store::open(&path).unwrap();
        assert_eq!(
            s.db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        s.record(span(1)).unwrap();
        s.flush().unwrap();
        for sql in [
            "UPDATE spans SET op='private prompt'",
            "UPDATE spans SET model='secret'",
            "UPDATE spans SET provider='name@example.org'",
            "UPDATE spans SET failed='error details'",
        ] {
            assert!(s.db.execute(sql, []).is_err());
        }
        drop(s);
        assert_eq!(count(&Store::open(&path).unwrap(), "spans"), 1);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn heartbeat_flushes_parent_and_poll_together() {
        let dir = crate::storage::tests::TempDir::new("fw-trace-writer");
        let recorder = Recorder::start(Store::open(dir.path()).unwrap()).unwrap();
        recorder.record_heartbeat(Duration::from_millis(9), Duration::from_millis(4), true);
        drop(recorder);
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(count(&s, "spans"), 2);
        let matched: i64 =
            s.db.query_row(
                "SELECT count(*) FROM spans p JOIN spans c
            ON p.trace=c.trace AND p.id=c.parent WHERE p.op='heartbeat' AND c.op='poll'
            AND p.duration_ms=9 AND c.duration_ms=4 AND p.failed AND c.failed",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(matched, 1);
    }

    /// A lock held by another process must not reach the daemon loop.
    #[test]
    fn heartbeat_does_not_wait_for_a_locked_database() {
        let dir = crate::storage::tests::TempDir::new("fw-trace-locked");
        let recorder = Recorder::start(Store::open(dir.path()).unwrap()).unwrap();
        let other = Store::open(dir.path()).unwrap();
        other.db.execute_batch("BEGIN IMMEDIATE").unwrap();
        let started = Instant::now();
        for _ in 0..QUEUED_HEARTBEATS {
            recorder.record_heartbeat(Duration::ZERO, Duration::ZERO, false);
        }
        assert!(started.elapsed() < sqlite_pool::MIN_BUSY_TIMEOUT);
        other.db.execute_batch("COMMIT").unwrap();
        drop(recorder);
        assert_eq!(count(&other, "spans"), 2 * QUEUED_HEARTBEATS as i64);
    }

    #[test]
    fn bounded_batch_retries_after_rollback() {
        let mut s = store();
        for id in 1..=CAPACITY {
            s.record(span(id as i64)).unwrap();
        }
        assert_eq!(count(&s, "spans"), 0);
        s.db.execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON rollups BEGIN SELECT RAISE(ABORT,'busy'); END;",
        )
        .unwrap();
        assert!(s.record(span(999)).is_err());
        assert_eq!(count(&s, "spans"), 0);
        assert_eq!(s.pending.len(), CAPACITY);
        s.db.execute_batch("DROP TRIGGER fail").unwrap();
        s.record(span(999)).unwrap();
        assert_eq!(count(&s, "spans"), CAPACITY as i64);
        s.flush().unwrap();
        assert_eq!(count(&s, "spans"), CAPACITY as i64 + 1);
    }

    #[test]
    fn a_late_bucket_failure_rolls_back_every_bucket_and_retries() {
        let rollups = |s: &Store| -> Vec<[i64; 3]> {
            s.db.prepare("SELECT bucket_ms,count,max_ms FROM rollups ORDER BY bucket_ms")
                .unwrap()
                .query_map([], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?]))
                .unwrap()
                .collect::<Result<_>>()
                .unwrap()
        };
        let at = |id, start_ms| Span { start_ms, ..span(id) };
        let mut s = store();
        s.record(at(1, 0)).unwrap();
        s.flush().unwrap();
        // Each bucket includes its first and last millisecond.
        for (id, start_ms) in [(2, 9_999), (3, 10_000), (4, 19_999), (5, 20_000)] {
            s.record(at(id, start_ms)).unwrap();
        }
        s.db.execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON rollups WHEN NEW.bucket_ms=20000
             BEGIN SELECT RAISE(ABORT,'busy'); END;",
        )
        .unwrap();
        assert!(s.flush().is_err());
        assert!(s.db.is_autocommit());
        assert_eq!(s.pending.len(), 4);
        assert_eq!(count(&s, "spans"), 1);
        assert_eq!(rollups(&s), [[0, 1, 1]]);
        s.db.execute_batch("DROP TRIGGER fail").unwrap();
        s.flush().unwrap();
        assert!(s.pending.is_empty());
        assert_eq!(rollups(&s), [[0, 2, 2], [10_000, 2, 4], [20_000, 1, 5]]);
        // The end of the last representable bucket saturates. Its span also moves
        // the cutoff to the wall clock, which expires the earlier buckets.
        s.record(at(6, i64::MAX)).unwrap();
        s.flush().unwrap();
        assert_eq!(rollups(&s), [[i64::MAX / 10_000 * 10_000, 1, 6]]);
    }

    #[test]
    fn nearest_rank_across_flushes_and_boundaries() {
        let mut s = store();
        for id in (1..=20).rev() {
            s.record(span(id)).unwrap();
            if id == 8 {
                s.flush().unwrap();
            }
        }
        s.record(span(1)).unwrap();
        s.record(Span {
            start_ms: 10000,
            ..span(21)
        })
        .unwrap();
        s.record(Span {
            provider: 8,
            ..span(22)
        })
        .unwrap();
        s.record(Span {
            op: Operation::Meter,
            ..span(23)
        })
        .unwrap();
        s.flush().unwrap();
        assert_eq!(count(&s, "rollups"), 4);
        let row:[i64;6]=s.db.query_row("SELECT count,errors,p50,p95,max_ms,tokens FROM rollups WHERE bucket_ms=0 AND op='poll' AND provider=7",[],|r| Ok([r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?])).unwrap();
        assert_eq!(row, [20, 1, 10, 19, 20, 60]);
    }

    #[test]
    fn expires_both_tables_and_rejects_stale_reinsertion() {
        let mut s = store();
        s.record(span(1)).unwrap();
        s.flush().unwrap();
        s.record(Span {
            start_ms: DAY_MS,
            ..span(2)
        })
        .unwrap();
        s.flush().unwrap();
        s.record(span(3)).unwrap();
        s.flush().unwrap();
        assert_eq!(count(&s, "spans"), 1);
        assert_eq!(count(&s, "rollups"), 1);
        assert_eq!(
            s.db.query_row("SELECT bucket_ms FROM rollups", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            DAY_MS
        );
    }

    #[test]
    fn future_clock_glitch_does_not_disable_recording() {
        let mut s = store();
        let now_ms = chrono::Utc::now().timestamp_millis();
        s.record(Span {
            start_ms: now_ms + 30 * DAY_MS,
            ..span(1)
        })
        .unwrap();
        s.flush().unwrap();
        s.record(Span {
            start_ms: now_ms,
            ..span(2)
        })
        .unwrap();
        s.flush().unwrap();
        let normal_present: i64 = s
            .db
            .query_row("SELECT count(*) FROM spans WHERE id = 2", [], |r| r.get(0))
            .unwrap();
        assert_eq!(normal_present, 1);
    }

    #[test]
    fn relaxed_durability_and_estimated_rows_gate_offset_prune() {
        use rusqlite::trace::{TraceEvent, TraceEventCodes};
        use std::sync::{Arc, Mutex};

        let dir = crate::storage::tests::TempDir::new("fw-trace-perf16");
        let mut s = Store::open(dir.path()).unwrap();
        let sync_mode: i64 = s
            .db
            .pragma_query_value(None, "synchronous", |r| r.get(0))
            .unwrap();
        assert_eq!(sync_mode, 1, "expected WAL Durability::Relaxed (NORMAL=1)");
        assert_eq!(s.estimated_rows, 0);

        let traced = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::clone(&traced);
        s.db.trace_v2(
            TraceEventCodes::SQLITE_TRACE_STMT,
            Some(move |ev: TraceEvent<'_>| {
                if let TraceEvent::Stmt(_, sql) = ev {
                    writer.lock().unwrap().push(sql.to_owned());
                }
            }),
        )
        .unwrap();

        let now_ms = chrono::Utc::now().timestamp_millis();
        for id in 1..=3 {
            s.record(Span {
                start_ms: now_ms,
                ..span(id)
            })
            .unwrap();
            s.flush().unwrap();
        }
        assert_eq!(s.estimated_rows, 3);
        assert!(
            traced.lock().unwrap().iter().all(|sql| !sql.contains("OFFSET")),
            "OFFSET prune must not run while estimated_rows <= MAX_SPANS"
        );

        // Duplicate insert must not inflate estimated_rows.
        s.record(Span {
            start_ms: now_ms,
            ..span(1)
        })
        .unwrap();
        s.flush().unwrap();
        assert_eq!(s.estimated_rows, 3);

        // Rollback must not mutate estimated_rows.
        s.db.execute_batch(
            "CREATE TRIGGER fail_est BEFORE INSERT ON rollups BEGIN SELECT RAISE(ABORT,'boom'); END;",
        )
        .unwrap();
        s.record(Span {
            start_ms: now_ms,
            ..span(4)
        })
        .unwrap();
        assert!(s.flush().is_err());
        assert_eq!(s.estimated_rows, 3);
        s.db.execute_batch("DROP TRIGGER fail_est").unwrap();
        s.flush().unwrap();
        assert_eq!(s.estimated_rows, 4);

        // Reopening initializes estimated_rows from persisted rows.
        drop(s);
        let reopened = Store::open(dir.path()).unwrap();
        assert_eq!(reopened.estimated_rows, 4);
    }
}
