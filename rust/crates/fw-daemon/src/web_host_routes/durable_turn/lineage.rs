//! Restart continuation lineage, one bounded run history per thread.
//!
//! This replaces the per-thread `sessions/restart-runs/*.json` files. A save
//! rewrites a thread's rows and appends its lifecycle event in one transaction.
use super::*;
use crate::restart_continuation::{ContinuationPlan, RunRecord, RunStatus, TurnStatus};

/// A thread's recorded runs, oldest first, with the pending continuation if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LineageRecord {
    pub(crate) runs: Vec<RunRecord>,
    pub(crate) continuation: Option<ContinuationPlan>,
    /// Why the newest run will not be continued. `None` while it may be.
    pub(crate) halt_reason: Option<String>,
}

/// Lifecycle event stored with a save.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LineageEvent<'a> {
    Scheduled,
    ScheduledWithPlan(&'a ContinuationPlan),
    Halted { quota_pct: Option<f64>, provider: &'a str },
}

/// Handle on the lineage rows of `prompt-turns.sqlite3`.
pub(crate) struct Lineage(Mutex<Connection>);

impl std::fmt::Debug for Lineage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Lineage")
    }
}

fn corrupt(what: &str) -> rusqlite::Error {
    rusqlite::Error::InvalidParameterName(format!("corrupt continuation lineage: {what}"))
}

fn encode<T: serde::Serialize>(value: &T) -> rusqlite::Result<String> {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => Ok(text),
        _ => Err(corrupt("status")),
    }
}

fn decode<T: serde::de::DeserializeOwned>(text: String) -> rusqlite::Result<T> {
    serde_json::from_value(Value::String(text)).map_err(|_| corrupt("status"))
}

fn emit(
    db: &rusqlite::Transaction<'_>,
    thread_id: &str,
    run_id: &str,
    reason: Option<&str>,
    consecutive_restarts: Option<usize>,
    event: LineageEvent<'_>,
) -> rusqlite::Result<()> {
    let (kind, payload) = match event {
        LineageEvent::Scheduled => (
            "continuation_scheduled",
            json!({"consecutive_restarts": consecutive_restarts}),
        ),
        LineageEvent::ScheduledWithPlan(plan) => (
            "continuation_scheduled",
            json!({"consecutive_restarts": consecutive_restarts, "plan": plan}),
        ),
        // A missing reading is reported as null, never as zero.
        LineageEvent::Halted { quota_pct, provider } => (
            "continuation_halted",
            json!({
                "reason": reason,
                "provider": provider,
                "quota_pct": quota_pct,
                "consecutive_restarts": consecutive_restarts,
            }),
        ),
    };
    events::record(db, Some(thread_id), Some(run_id), kind, Some(&payload))
}

// Without INDEXED BY, SQLite can favor the seq-ordered thread index and
// walk the entire thread to avoid sorting the two matching event kinds.
pub(super) const CONTINUATION_LOOKUP: &str =
    "SELECT kind, payload_json FROM turn_events INDEXED BY turn_events_lookup
     WHERE thread_id=?1 AND prompt_id=?2
       AND kind IN ('continuation_scheduled', 'continuation_halted')
     ORDER BY seq LIMIT 1";

impl Lineage {
    /// Connect to the shared database under `dir`, migrating it if needed.
    pub(crate) fn for_dir(dir: &std::path::Path) -> rusqlite::Result<Self> {
        Ok(Self(Mutex::new(connect(dir)?)))
    }

    fn db(&self) -> rusqlite::Result<std::sync::MutexGuard<'_, Connection>> {
        self.0.lock().map_err(|_| corrupt("poisoned handle"))
    }

    pub(crate) fn load(&self, thread_id: &str) -> rusqlite::Result<Option<LineageRecord>> {
        let db = self.db()?;
        let mut statement = db.prepare(
            "SELECT run_id, status, requested_at_ms, completed_at_ms, restart_continuation_of,
                    started, latest_turn, plan_json, halt_reason
             FROM continuation_runs WHERE thread_id=? ORDER BY ordinal",
        )?;
        let mut record = LineageRecord {
            runs: Vec::new(),
            continuation: None,
            halt_reason: None,
        };
        let mut rows = statement.query([thread_id])?;
        while let Some(row) = rows.next()? {
            record.runs.push(RunRecord {
                id: row.get(0)?,
                status: decode::<RunStatus>(row.get(1)?)?,
                requested_at_ms: row.get(2)?,
                completed_at_ms: row.get(3)?,
                restart_continuation_of: row.get(4)?,
                started: row.get(5)?,
                latest_turn: row
                    .get::<_, Option<String>>(6)?
                    .map(decode::<TurnStatus>)
                    .transpose()?,
            });
            // Only the newest row carries the plan and the halt reason.
            record.continuation = row
                .get::<_, Option<String>>(7)?
                .map(|raw| serde_json::from_str(&raw).map_err(|_| corrupt("plan")))
                .transpose()?;
            record.halt_reason = row.get(8)?;
        }
        Ok((!record.runs.is_empty()).then_some(record))
    }

    /// Replace a thread's history. The event, when given, describes the newest run.
    pub(crate) fn save(
        &self,
        thread_id: &str,
        record: &LineageRecord,
        event: Option<LineageEvent<'_>>,
    ) -> rusqlite::Result<()> {
        let newest = record.runs.last().ok_or_else(|| corrupt("empty history"))?;
        let plan = record
            .continuation
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| corrupt("plan"))?;
        let mut db = self.db()?;
        let db = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        db.prepare_cached("DELETE FROM continuation_runs WHERE thread_id=?")?.execute([thread_id])?;
        let now = Utc::now().to_rfc3339();
        let mut insert = db.prepare_cached(
            "INSERT INTO continuation_runs(thread_id, ordinal, run_id, status, requested_at_ms,
                    completed_at_ms, restart_continuation_of, started, latest_turn, plan_json,
                    halt_reason, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
        )?;
        for (ordinal, run) in record.runs.iter().enumerate() {
            let newest_row = ordinal + 1 == record.runs.len();
            insert.execute(
                params![
                    thread_id,
                    ordinal as i64,
                    run.id,
                    encode(&run.status)?,
                    run.requested_at_ms,
                    run.completed_at_ms,
                    run.restart_continuation_of,
                    run.started,
                    run.latest_turn.as_ref().map(encode).transpose()?,
                    plan.as_deref().filter(|_| newest_row),
                    record.halt_reason.as_deref().filter(|_| newest_row),
                    now,
                ],
            )?;
        }
        drop(insert);
        if let Some(event) = event {
            emit(
                &db,
                thread_id,
                &newest.id,
                record.halt_reason.as_deref(),
                Some(record.runs.len() - 1),
                event,
            )?;
        }
        db.commit()
    }

    /// Append one event for a delegate run, which keeps no lineage rows.
    pub(crate) fn record_event(
        &self,
        thread_id: &str,
        run_id: &str,
        reason: Option<&str>,
        event: LineageEvent<'_>,
    ) -> rusqlite::Result<()> {
        let mut db = self.db()?;
        let db = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        emit(&db, thread_id, run_id, reason, None, event)?;
        db.commit()
    }

    /// Keep the latest events plus any older decision still needed for recovery.
    /// A delegate decision has no lineage row. Only a persisted terminal
    /// envelope proves that its event is safe to discard.
    pub(crate) fn prune_events<'a>(
        &self, terminal_delegates: impl Iterator<Item = &'a str>,
    ) -> rusqlite::Result<()> {
        const KEEP_EVENTS: i64 = 50_000;
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let cutoff: Option<i64> = tx.query_row(
            "SELECT (SELECT seq FROM turn_events ORDER BY seq DESC LIMIT 1 OFFSET ?)",
            [KEEP_EVENTS], |row| row.get(0),
        )?;
        if let Some(cutoff) = cutoff {
            tx.execute_batch("CREATE TEMP TABLE settled_delegates(id TEXT PRIMARY KEY)")?;
            {
                let mut insert = tx.prepare("INSERT OR IGNORE INTO settled_delegates VALUES(?)")?;
                for id in terminal_delegates {
                    insert.execute([id])?;
                }
            }
            tx.execute(
                "DELETE FROM turn_events AS e WHERE seq <= ? AND (
                    kind NOT GLOB 'continuation_*' OR
                    CASE WHEN e.thread_id GLOB 'delegate_recovery_*'
                    THEN e.prompt_id IN (SELECT id FROM settled_delegates)
                    ELSE EXISTS (SELECT 1 FROM continuation_runs WHERE thread_id=e.thread_id)
                      AND NOT EXISTS (
                        SELECT 1 FROM continuation_runs AS r
                        WHERE r.thread_id=e.thread_id AND r.run_id=e.prompt_id AND
                          (r.plan_json IS NOT NULL OR
                           (r.halt_reason IS NOT NULL AND r.halt_note_appended_at IS NULL))
                      )
                    END
                )", [cutoff],
            )?;
            tx.execute_batch("DROP TABLE temp.settled_delegates")?;
        }
        tx.commit()
    }

    pub(crate) fn mark_halt_notified(&self, thread: &str, run: &str) -> rusqlite::Result<()> {
        self.db()?.prepare_cached(
            "UPDATE continuation_runs SET halt_note_appended_at=?1
             WHERE thread_id=?2 AND run_id=?3 AND halt_reason IS NOT NULL
               AND halt_note_appended_at IS NULL"
        )?.execute(params![Utc::now().to_rfc3339(), thread, run])?;
        Ok(())
    }

    /// Threads whose newest recorded run never reached a terminal status.
    pub(crate) fn running_threads(&self) -> rusqlite::Result<Vec<String>> {
        let db = self.db()?;
        let running = encode(&RunStatus::Running)?;
        db.prepare(
            "WITH newest AS (
                SELECT thread_id, MAX(ordinal) AS ordinal FROM continuation_runs GROUP BY thread_id
             )
             SELECT thread_id FROM continuation_runs JOIN newest USING(thread_id, ordinal)
             WHERE status=?1
             ORDER BY thread_id",
        )?
        .query_map([running], |row| row.get(0))?
        .collect()
    }

    /// Threads whose newest recorded run has a halt reason (for notification repair).
    pub(crate) fn halted_threads(&self) -> rusqlite::Result<Vec<String>> {
        let db = self.db()?;
        db.prepare(
            "WITH newest AS (
                SELECT thread_id, MAX(ordinal) AS ordinal FROM continuation_runs GROUP BY thread_id
             )
             SELECT thread_id FROM continuation_runs JOIN newest USING(thread_id, ordinal)
             WHERE halt_reason IS NOT NULL AND halt_note_appended_at IS NULL
             ORDER BY thread_id",
        )?
        .query_map([], |row| row.get(0))?
        .collect()
    }

    /// Earliest recorded continuation lifecycle event for `(thread_id, run_id)`.
    pub(crate) fn recorded_continuation_event(
        &self,
        thread_id: &str,
        run_id: &str,
    ) -> rusqlite::Result<Option<(String, Option<Value>)>> {
        let db = self.db()?;
        let mut statement = db.prepare_cached(CONTINUATION_LOOKUP)?;
        let mut rows = statement.query(params![thread_id, run_id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let kind: String = row.get(0)?;
        let payload = row
            .get::<_, Option<String>>(1)?
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        Ok(Some((kind, payload)))
    }
}
