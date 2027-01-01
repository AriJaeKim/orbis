//! Durable incident log: one row per stretch of failures of one schedule.
//!
//! Rows are derived from the run receipts `schedules.json` is about to record
//! and are written in the same `schedule-state.sqlite3` transaction that
//! persists them. Only a machine reason code is kept, never a run's text.
use super::state_db::{Access, sql};
use super::*;
use fw_contract::schedule_incidents::{
    ScheduleIncidentKind, ScheduleIncidentResolution, ScheduleIncidentStatus, ScheduleIncidentUpdate, ScheduleIncident,
};
use fw_core::policy_eval::compute::REPLAN_STALL_COUNT;
use rusqlite::{Connection, Row, params};
use std::collections::BTreeMap;

pub(super) const TABLE: &str = "schedule_incidents";
/// Resolved incidents kept for one schedule.
pub(super) const MAX_RESOLVED_PER_SCHEDULE: i64 = 20;
/// Resolved incidents in one list reply. Unresolved ones are at most one per schedule.
pub(super) const MAX_RESOLVED_LISTED: i64 = 50;
const MAX_REASON_LEN: usize = 64;

// Added without a new `user_version`, so an older daemon can still open the database.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS schedule_incidents (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    reason TEXT,
    occurrence_id TEXT NOT NULL,
    run_number INTEGER NOT NULL,
    failure_count INTEGER NOT NULL,
    opened_at_ms INTEGER NOT NULL,
    last_failure_at_ms INTEGER NOT NULL,
    acknowledged_at_ms INTEGER,
    resolved_at_ms INTEGER,
    resolution TEXT
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS schedule_incidents_unresolved
    ON schedule_incidents (job_id) WHERE resolved_at_ms IS NULL;
";
const COLUMNS: &str = "id, job_id, kind, reason, occurrence_id, run_number, failure_count, \
    opened_at_ms, last_failure_at_ms, acknowledged_at_ms, resolved_at_ms, resolution";

/// False until the first incident of this database.
pub(super) fn table_exists(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [TABLE],
        |row| row.get(0),
    )
}

#[derive(Debug)]
enum Effect {
    Failed {
        kind: ScheduleIncidentKind,
        reason: Option<String>,
        /// A first monitor failure only counts toward an incident that is already open.
        opens: bool,
    },
    /// A run succeeded. A manual run skips the monitor, so it says nothing about it.
    Succeeded { manual: bool },
    /// The monitor ran and saw no change.
    MonitorHealthy,
}

/// What one newly finished run means for its schedule's incident.
#[derive(Debug)]
pub(super) struct Change {
    schedule_id: String,
    occurrence_id: String,
    run_number: i64,
    at_ms: i64,
    effect: Effect,
}

impl Change {
    /// Whether this change may need the database created.
    pub(super) fn opens(&self) -> bool {
        matches!(self.effect, Effect::Failed { opens: true, .. })
    }
}

fn stripped(summary: &str) -> &str {
    summary
        .strip_prefix(SCHEDULE_OUTCOME_ERROR_PREFIX)
        .unwrap_or(summary)
        .trim()
}

fn failure_text(run: &ScheduleRunRecord) -> &str {
    stripped(run.summary.as_deref().unwrap_or_default())
}

/// The leading `snake_case` code of a failure. Anything else could be free text, so it is dropped.
fn reason_code(text: &str) -> Option<String> {
    let code = text.split(':').next().unwrap_or_default().trim();
    (code.len() <= MAX_REASON_LEN
        && code.contains('_')
        && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
    .then(|| code.to_owned())
}

fn is_monitor_failure(run: &ScheduleRunRecord) -> bool {
    run.status == OccurrenceStatus::Failed && failure_text(run).starts_with("monitor_")
}

fn is_cancelled(text: &str) -> bool {
    let code = text.split(':').next().unwrap_or_default().trim_end();
    code.ends_with("cancelled") || code.ends_with("canceled")
}

fn effect(record: &ScheduleRecord, run: &ScheduleRunRecord) -> Option<Effect> {
    let text = failure_text(run);
    match run.status {
        OccurrenceStatus::Pending => None,
        OccurrenceStatus::Succeeded => Some(Effect::Succeeded { manual: run.manual }),
        OccurrenceStatus::Skipped => {
            text.starts_with(monitor::NO_CHANGE_PREFIX).then_some(Effect::MonitorHealthy)
        }
        // Someone stopped it on purpose.
        OccurrenceStatus::Failed if is_cancelled(text) => None,
        OccurrenceStatus::Failed => {
            let reason = reason_code(text);
            if is_monitor_failure(run) {
                let previous = record
                    .run_history
                    .iter()
                    .filter(|row| {
                        !row.manual
                            && row.run_number < run.run_number
                            && row.status != OccurrenceStatus::Pending
                    })
                    .max_by_key(|row| row.run_number);
                return Some(Effect::Failed {
                    kind: ScheduleIncidentKind::MonitorFailure,
                    reason,
                    opens: previous.is_some_and(is_monitor_failure),
                });
            }
            let stalled = run.run_number == record.run_count
                && (record.compute.is_some_and(|c| c.stall_count >= REPLAN_STALL_COUNT)
                    || record.last_outcome.as_deref().map(stripped) == Some("replan_required"));
            let lower = text.to_ascii_lowercase();
            let kind = if stalled {
                ScheduleIncidentKind::Stalled
            } else if ["timed out", "timeout", "timed_out"].iter().any(|t| lower.contains(t)) {
                ScheduleIncidentKind::Timeout
            } else {
                ScheduleIncidentKind::Failure
            };
            Some(Effect::Failed { kind, reason, opens: true })
        }
    }
}

// Two consecutive incident failures start a refractory period. At three,
// admit just one probe after the cooldown. Use the existing durable receipt
// history and deadline so a restart cannot shorten or re-roll the delay.
const OPEN_AFTER: usize = 3;
const MAX_BACKOFF_MS: i64 = 60 * 60 * 1_000;

fn failures(record: &ScheduleRecord) -> usize {
    record.run_history.iter().rev()
        .filter(|run| !run.manual)
        .skip_while(|run| run.status == OccurrenceStatus::Pending)
        .take_while(|run| matches!(effect(record, run), Some(Effect::Failed { .. })))
        .count()
}

pub(super) fn probing(record: &ScheduleRecord) -> bool {
    record.run_history.iter().rev().find(|run| !run.manual)
        .is_some_and(|run| run.status == OccurrenceStatus::Pending)
        && failures(record) >= OPEN_AFTER
}

pub(super) fn backoff(record: &mut ScheduleRecord, number: u64) {
    use sha2::{Digest, Sha256};

    // Manual runs, late receipts and explicit retry rungs keep their semantics.
    let Some(run) = record.run_history.iter().rev().find(|r| !r.manual) else { return };
    if run.run_number != number || record.status != ScheduleStatus::Active
        || record.retry.is_some() || run.status != OccurrenceStatus::Failed
    {
        return;
    }
    let count = failures(record);
    if count < 2 {
        return;
    }
    let base = (120_000_i64 << (count - 2).min(5)).min(MAX_BACKOFF_MS);
    // Deterministic positive jitter, bounded to 10% and the one-hour ceiling.
    let digest = Sha256::digest(run.occurrence_id.as_bytes());
    let jitter = base * i64::from(digest[0]) / (10 * 255);
    let until = run.finished_at_ms.unwrap_or(run.fired_at_ms)
        .saturating_add((base + jitter).min(MAX_BACKOFF_MS));
    if let Some(next) = &mut record.next_run_at_ms {
        let target = (*next).max(until);
        *next = match &record.cadence {
            ScheduleCadence::Cron { .. } => {
                compute_next_run_ms(&record.cadence, target.saturating_sub(1)).unwrap_or(target)
            }
            ScheduleCadence::Interval { .. } => target,
        };
    }
}

/// Every run that `new` finishes and `old` had not, oldest first per schedule.
pub(super) fn changes(
    old: &BTreeMap<String, ScheduleRecord>,
    new: &BTreeMap<String, ScheduleRecord>,
) -> Vec<Change> {
    let mut changes = Vec::new();
    for (id, record) in new {
        let Some(before) = old.get(id).filter(|old| old.run_history != record.run_history) else {
            continue;
        };
        let mut finished: Vec<&ScheduleRunRecord> = record
            .run_history
            .iter()
            .filter(|run| {
                let known = before.run_history.iter().find(|r| r.occurrence_id == run.occurrence_id);
                known.is_none_or(|known| known.status == OccurrenceStatus::Pending)
            })
            .collect();
        finished.sort_by_key(|run| run.run_number);
        changes.extend(finished.into_iter().filter_map(|run| {
            Some(Change {
                schedule_id: id.clone(),
                occurrence_id: run.occurrence_id.clone(),
                run_number: i64::try_from(run.run_number).unwrap_or(i64::MAX),
                at_ms: run.finished_at_ms.unwrap_or(run.fired_at_ms),
                effect: effect(record, run)?,
            })
        }));
    }
    changes
}

fn kind_name(kind: ScheduleIncidentKind) -> &'static str {
    match kind {
        ScheduleIncidentKind::Failure => "failure",
        ScheduleIncidentKind::Timeout => "timeout",
        ScheduleIncidentKind::MonitorFailure => "monitor_failure",
        ScheduleIncidentKind::Stalled => "stalled",
    }
}

fn trim_resolved(conn: &Connection, schedule_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM schedule_incidents WHERE job_id = ?1 AND resolved_at_ms IS NOT NULL
         AND id NOT IN (SELECT id FROM schedule_incidents
             WHERE job_id = ?1 AND resolved_at_ms IS NOT NULL ORDER BY id DESC LIMIT ?2)",
        params![schedule_id, MAX_RESOLVED_PER_SCHEDULE],
    )?;
    Ok(())
}

/// Apply `changes` inside the caller's transaction.
pub(super) fn apply(conn: &Connection, changes: &[Change]) -> rusqlite::Result<()> {
    if changes.iter().any(Change::opens) {
        conn.execute_batch(SCHEMA)?;
    } else if !table_exists(conn)? {
        return Ok(());
    }
    for change in changes {
        let id = change.schedule_id.as_str();
        let recovered = match &change.effect {
            Effect::Failed { kind, reason, opens } => {
                let kind = kind_name(*kind);
                // A monitor failure does not replace the failure a run already reported:
                // a healthy monitor would then resolve it. An older run that finishes late only counts.
                let updated = conn.execute(
                    "UPDATE schedule_incidents SET
                        reason = CASE WHEN ?5 < run_number OR (?2 = 'monitor_failure' AND kind <> ?2)
                            THEN reason ELSE ?3 END,
                        kind = CASE WHEN ?5 < run_number OR ?2 = 'monitor_failure' THEN kind ELSE ?2 END,
                        occurrence_id = CASE WHEN ?5 < run_number THEN occurrence_id ELSE ?4 END,
                        run_number = MAX(run_number, ?5), failure_count = failure_count + 1,
                        last_failure_at_ms = MAX(last_failure_at_ms, ?6)
                     WHERE job_id = ?1 AND resolved_at_ms IS NULL",
                    params![id, kind, reason, change.occurrence_id, change.run_number, change.at_ms],
                )?;
                if updated == 0 && *opens {
                    conn.execute(
                        "INSERT INTO schedule_incidents (job_id, kind, reason, occurrence_id,
                            run_number, failure_count, opened_at_ms, last_failure_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)",
                        params![id, kind, reason, change.occurrence_id, change.run_number, change.at_ms],
                    )?;
                }
                continue;
            }
            Effect::Succeeded { manual: false } => "",
            Effect::Succeeded { manual: true } => " AND kind <> 'monitor_failure'",
            Effect::MonitorHealthy => " AND kind = 'monitor_failure'",
        };
        // A run that started before the latest failure proves no recovery.
        conn.execute(
            &format!(
                "UPDATE schedule_incidents SET resolved_at_ms = ?2, resolution = 'recovered'
                 WHERE job_id = ?1 AND resolved_at_ms IS NULL AND run_number < ?3{recovered}"
            ),
            params![id, change.at_ms, change.run_number],
        )?;
        trim_resolved(conn, id)?;
    }
    Ok(())
}

fn count(row: &Row<'_>, index: usize) -> rusqlite::Result<u64> {
    Ok(u64::try_from(row.get::<_, i64>(index)?).unwrap_or(0))
}

fn read_row(row: &Row<'_>) -> rusqlite::Result<ScheduleIncident> {
    let acknowledged_at_ms: Option<i64> = row.get(9)?;
    let resolved_at_ms: Option<i64> = row.get(10)?;
    Ok(ScheduleIncident {
        id: row.get(0)?,
        schedule_id: row.get(1)?,
        schedule_name: String::new(),
        kind: match row.get_ref(2)?.as_str()? {
            "timeout" => ScheduleIncidentKind::Timeout,
            "monitor_failure" => ScheduleIncidentKind::MonitorFailure,
            "stalled" => ScheduleIncidentKind::Stalled,
            _ => ScheduleIncidentKind::Failure,
        },
        status: match (resolved_at_ms, acknowledged_at_ms) {
            (Some(_), _) => ScheduleIncidentStatus::Resolved,
            (None, Some(_)) => ScheduleIncidentStatus::Acknowledged,
            (None, None) => ScheduleIncidentStatus::Open,
        },
        reason: row.get(3)?,
        occurrence_id: row.get(4)?,
        run_number: count(row, 5)?,
        failure_count: count(row, 6)?,
        opened_at_ms: row.get(7)?,
        last_failure_at_ms: row.get(8)?,
        acknowledged_at_ms,
        resolved_at_ms,
        resolution: row.get_ref(11)?.as_str_or_null()?.map(|text| match text {
            "recovered" => ScheduleIncidentResolution::Recovered,
            _ => ScheduleIncidentResolution::Manual,
        }),
    })
}

impl ScheduleStore {
    /// Unresolved incidents by latest failure, then the newest resolved ones.
    pub fn incidents(&self) -> Result<Vec<ScheduleIncident>, ScheduleError> {
        let rows = self
            .with_state_db(Access::Read, |conn| {
                if !sql(table_exists(conn))? {
                    return Ok(Vec::new());
                }
                let mut select = sql(conn.prepare(&format!(
                    "SELECT {COLUMNS} FROM schedule_incidents
                     WHERE resolved_at_ms IS NULL OR id IN (SELECT id FROM schedule_incidents
                         WHERE resolved_at_ms IS NOT NULL ORDER BY resolved_at_ms DESC, id DESC LIMIT ?1)
                     ORDER BY resolved_at_ms IS NOT NULL,
                         COALESCE(resolved_at_ms, last_failure_at_ms) DESC, id DESC"
                )))?;
                sql(select.query_map([MAX_RESOLVED_LISTED], read_row).and_then(Iterator::collect))
            })?
            .unwrap_or_default();
        if rows.is_empty() {
            return Ok(rows);
        }
        let names: BTreeMap<String, String> =
            self.list()?.into_iter().map(|record| (record.id, record.name)).collect();
        // A schedule deleted since the read takes its incidents with it.
        Ok(rows
            .into_iter()
            .filter_map(|mut row| {
                row.schedule_name.clone_from(names.get(&row.schedule_id)?);
                Some(row)
            })
            .collect())
    }

    /// Acknowledge or resolve one incident. Repeating it changes nothing.
    pub fn update_incident(
        &self,
        id: i64,
        update: ScheduleIncidentUpdate,
        now_ms: i64,
    ) -> Result<ScheduleIncident, ScheduleError> {
        self.mutate_and_persist(|records| {
            let mut row = self.edit_incident(id, update, now_ms)?;
            row.schedule_name = records.get(&row.schedule_id)
                .ok_or_else(|| ScheduleError::NotFound(id.to_string()))?.name.clone();
            Ok((false, row))
        })
    }

    fn edit_incident(
        &self,
        id: i64,
        update: ScheduleIncidentUpdate,
        now_ms: i64,
    ) -> Result<ScheduleIncident, ScheduleError> {
        let missing = || ScheduleError::NotFound(id.to_string());
        self
            .with_state_db(Access::Edit, |conn| {
                if !sql(table_exists(conn))? {
                    return Err(missing());
                }
                let set = match update {
                    ScheduleIncidentUpdate::Acknowledged => {
                        "acknowledged_at_ms = COALESCE(acknowledged_at_ms, ?2)"
                    }
                    ScheduleIncidentUpdate::Resolved => "resolved_at_ms = ?2, resolution = 'manual'",
                };
                sql(conn.execute(
                    &format!(
                        "UPDATE schedule_incidents SET {set} WHERE id = ?1 AND resolved_at_ms IS NULL"
                    ),
                    [id, now_ms],
                ))?;
                let row = conn.query_row(
                    &format!("SELECT {COLUMNS} FROM schedule_incidents WHERE id = ?1"),
                    [id],
                    read_row,
                );
                let row = match row {
                    Err(rusqlite::Error::QueryReturnedNoRows) => return Err(missing()),
                    row => sql(row)?,
                };
                sql(trim_resolved(conn, &row.schedule_id))?;
                Ok(row)
            })?
            .ok_or_else(missing)
    }
}
