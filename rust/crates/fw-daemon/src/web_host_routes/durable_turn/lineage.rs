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
        db.execute("DELETE FROM continuation_runs WHERE thread_id=?", [thread_id])?;
        let now = Utc::now().to_rfc3339();
        for (ordinal, run) in record.runs.iter().enumerate() {
            let newest_row = ordinal + 1 == record.runs.len();
            db.execute(
                "INSERT INTO continuation_runs(thread_id, ordinal, run_id, status, requested_at_ms,
                    completed_at_ms, restart_continuation_of, started, latest_turn, plan_json,
                    halt_reason, updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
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

    /// Threads whose newest recorded run never reached a terminal status.
    pub(crate) fn running_threads(&self) -> rusqlite::Result<Vec<String>> {
        let db = self.db()?;
        let running = encode(&RunStatus::Running)?;
        db.prepare(
            "SELECT thread_id FROM continuation_runs AS run WHERE status=?1 AND ordinal=
             (SELECT MAX(ordinal) FROM continuation_runs WHERE thread_id=run.thread_id)
             ORDER BY thread_id",
        )?
        .query_map([running], |row| row.get(0))?
        .collect()
    }

    /// Threads whose newest recorded run has a halt reason (for notification repair).
    pub(crate) fn halted_threads(&self) -> rusqlite::Result<Vec<String>> {
        let db = self.db()?;
        db.prepare(
            "SELECT thread_id FROM continuation_runs AS run WHERE halt_reason IS NOT NULL AND ordinal=
             (SELECT MAX(ordinal) FROM continuation_runs WHERE thread_id=run.thread_id)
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
        let mut statement = db.prepare(
            "SELECT kind, payload_json FROM turn_events
             WHERE thread_id=?1 AND prompt_id=?2
               AND kind IN ('continuation_scheduled', 'continuation_halted')
             ORDER BY seq LIMIT 1",
        )?;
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
