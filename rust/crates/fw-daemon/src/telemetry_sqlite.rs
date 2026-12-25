//! Optional local timing data. The writer accepts only numeric identifiers,
//! closed operation names and measurements. Never pass payloads or error strings.
use std::{collections::BTreeSet, path::Path, time::Duration};

use rusqlite::{Connection, OpenFlags, Result, params};

const CAPACITY: usize = 256;
const DAY_MS: i64 = 86_400_000;
const SCHEMA: &str = "
PRAGMA trusted_schema=OFF;
PRAGMA secure_delete=ON;
PRAGMA temp_store=MEMORY;
PRAGMA journal_mode=WAL;
PRAGMA wal_autocheckpoint=256;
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
}

impl Store {
    pub(crate) fn from_env(dir: &Path) -> Option<Self> {
        if std::env::var_os("ORBIS_LOCAL_TRACE").as_deref() != Some("1".as_ref()) {
            return None;
        }
        Self::open(dir).ok()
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
        db.busy_timeout(Duration::ZERO)?;
        db.execute_batch(SCHEMA)?;
        Ok(Self {
            db,
            pending: Vec::with_capacity(CAPACITY),
        })
    }

    pub(crate) fn record_heartbeat(&mut self, elapsed: Duration, poll: Duration, failed: bool) {
        let Ok(random) = getrandom::u64() else { return };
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
        // A failed write must never fail a heartbeat. Retry the bounded batch next tick.
        let child = Span {
            id: 2,
            parent: Some(1),
            op: Operation::Poll,
            duration_ms: u32::try_from(poll.as_millis()).unwrap_or(u32::MAX),
            ..span
        };
        let _ = self
            .record(span)
            .and_then(|_| self.record(child))
            .and_then(|_| self.flush());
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
        let tx = self.db.transaction()?;
        let mut buckets = BTreeSet::new();
        {
            let mut insert = tx.prepare(
                "INSERT INTO spans VALUES (?,?,?,?,?,?,?,?,?,?) ON CONFLICT(trace,id) DO NOTHING",
            )?;
            for s in &self.pending {
                let op = match s.op {
                    Operation::Heartbeat => "heartbeat",
                    Operation::Poll => "poll",
                    Operation::Meter => "meter",
                    Operation::Model => "model",
                };
                insert.execute(params![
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
                ])?;
                buckets.insert(s.start_ms / 10000 * 10000);
            }
        }
        // Keep 24h relative to the earlier of wall-clock now and the newest event
        // so a single future-dated clock glitch can never permanently prune later spans.
        let now_ms = chrono::Utc::now().timestamp_millis();
        let latest: i64 = tx.query_row("SELECT max(start_ms) FROM spans", [], |r| r.get(0))?;
        let anchor = latest.min(now_ms);
        let cutoff = anchor / 10000 * 10000 - DAY_MS + 10000;
        tx.execute("DELETE FROM spans WHERE start_ms < ?", [cutoff])?;
        tx.execute("DELETE FROM rollups WHERE bucket_ms < ?", [cutoff])?;
        {
            let mut prune = tx.prepare(
                "DELETE FROM spans WHERE rowid IN
                (SELECT rowid FROM spans ORDER BY start_ms DESC,rowid DESC LIMIT -1 OFFSET 100000)
                RETURNING start_ms/10000*10000",
            )?;
            for bucket in prune.query_map([], |r| r.get::<_, i64>(0))? {
                buckets.insert(bucket?);
            }
        }
        for bucket in buckets {
            tx.execute("DELETE FROM rollups WHERE bucket_ms=?", [bucket])?;
            // Nearest-rank percentiles. Use inclusive upper bound to avoid overflow.
            tx.execute(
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
                [bucket, bucket.saturating_add(9999)],
            )?;
        }
        tx.commit()?;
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
        }
    }

    fn count(s: &Store, table: &str) -> i64 {
        s.db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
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
        let mut s = store();
        s.record_heartbeat(Duration::from_millis(9), Duration::from_millis(4), true);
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
}
