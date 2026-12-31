//! Occurrence history, stable run tokens and bounded outcomes.

use super::*;

/// Fired occurrences retained per schedule; only the oldest terminal entry may be evicted.
pub const MAX_RUN_HISTORY: usize = 10;
/// Upper bound (bytes, cut at a char boundary) for stored outcome summaries.
pub const MAX_OUTCOME_SUMMARY_LEN: usize = 256;
const OCCURRENCE_ID_PREFIX: &str = "occ";
const OCCURRENCE_ID_SEPARATOR: char = ':';

/// Lifecycle of one fired occurrence. `Pending` is set by `tick_due`; the other
/// states are terminal and can be bound exactly once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OccurrenceStatus {
    Pending,
    Succeeded,
    Failed,
    Skipped,
}

/// One entry of a schedule's bounded run history.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ScheduleRunRecord {
    pub occurrence_id: String,
    pub run_number: u64,
    pub scheduled_for_ms: i64,
    pub fired_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub status: OccurrenceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Fired by hand, not by the cadence.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manual: bool,
    /// Tool calls the run made. Absent means unknown, which is not zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls_attempted: Option<u64>,
}

/// Terminal result reported for one fired occurrence.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OccurrenceOutcome {
    pub status: OccurrenceStatus,
    pub finished_at_ms: i64,
    #[serde(default)]
    pub summary: Option<String>,
}

/// What `record_occurrence_outcome` did with a reported outcome. Only
/// `Recorded` changes state; every other disposition is a no-op.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum OccurrenceOutcomeDisposition {
    /// The outcome was bound to its pending occurrence.
    Recorded { run: ScheduleRunRecord },
    /// The occurrence already has a terminal outcome.
    Duplicate,
    /// The occurrence fired but has been evicted from the bounded history.
    Stale,
    /// The token is malformed, names another schedule, or was never issued.
    Mismatched,
}

/// Build the stable token for one firing. `run_number` is monotonic per
/// schedule, so the token stays unique even if the wall clock moves backwards.
pub fn occurrence_id_for(schedule_id: &str, run_number: u64, scheduled_for_ms: i64) -> String {
    format!(
        "{OCCURRENCE_ID_PREFIX}{OCCURRENCE_ID_SEPARATOR}{schedule_id}{OCCURRENCE_ID_SEPARATOR}{run_number}{OCCURRENCE_ID_SEPARATOR}{scheduled_for_ms}"
    )
}

/// Cross-host wire encoding: u64 BE byte length, UTF-8 ID, i64 BE due slot.
/// Include owner and slot in the envelope so artifact paths remain verifiable.
pub(super) fn fleet_once_id(schedule_id: &str, due_slot_ms: i64) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::new()
        .chain_update((schedule_id.len() as u64).to_be_bytes())
        .chain_update(schedule_id.as_bytes())
        .chain_update(due_slot_ms.to_be_bytes())
        .finalize();
    format!(
        "fleet_once:{schedule_id}:{}:{due_slot_ms}",
        hex::encode(digest)
    )
}

pub(super) fn valid_artifact_stem(stem: &str) -> bool {
    stem.parse::<u64>()
        .is_ok_and(|n| n != 0 && n.to_string() == stem)
        || (stem.len() == 64
            && stem
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
}

/// Return the owner and a safe artifact stem (legacy number or full digest).
pub(super) fn parse_occurrence_id(raw: &str) -> Option<(&str, &str)> {
    let mut parts = raw.rsplitn(3, OCCURRENCE_ID_SEPARATOR);
    let slot = parts.next()?.parse().ok()?;
    let stem = parts.next()?;
    let owner = parts.next()?;
    if let Some(id) = owner.strip_prefix("fleet_once:") {
        return (fleet_once_id(id, slot) == raw).then_some((id, stem));
    }
    let id = owner
        .strip_prefix(OCCURRENCE_ID_PREFIX)?
        .strip_prefix(OCCURRENCE_ID_SEPARATOR)?;
    (occurrence_id_for(id, stem.parse().ok()?, slot) == raw).then_some((id, stem))
}

/// Classify a token that matches no entry in `record.run_history`.
pub(super) fn classify_unbound_occurrence(
    record: &ScheduleRecord,
    occurrence_id: &str,
) -> OccurrenceOutcomeDisposition {
    let Some((_, stem)) = parse_occurrence_id(occurrence_id).filter(|(id, _)| *id == record.id)
    else {
        return OccurrenceOutcomeDisposition::Mismatched;
    };
    let evicted = if occurrence_id.starts_with("fleet_once:") {
        record.run_count > record.run_history.len() as u64
            && occurrence_id
                .rsplit_once(':')
                .and_then(|(_, slot)| slot.parse::<i64>().ok())
                .is_some_and(|slot| record.run_history.iter().all(|r| r.scheduled_for_ms > slot))
    } else {
        stem.parse::<u64>().is_ok_and(|number| {
            (1..=record.run_count).contains(&number)
                && !record.run_history.iter().any(|r| r.run_number == number)
        })
    };
    if evicted {
        OccurrenceOutcomeDisposition::Stale
    } else {
        OccurrenceOutcomeDisposition::Mismatched
    }
}

/// Replace control characters, trim, and cap at [`MAX_OUTCOME_SUMMARY_LEN`].
pub(super) fn bounded_summary(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = cleaned.trim();
    let mut end = trimmed.len().min(MAX_OUTCOME_SUMMARY_LEN);
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim_end().to_owned()
}

/// Make arbitrary dispatcher text safe to persist as `last_outcome`: no control
/// characters, at most [`MAX_OUTCOME_LEN`] bytes, cut on a character boundary.
pub(super) fn sanitize_outcome(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.len() <= MAX_OUTCOME_LEN {
        return trimmed.to_owned();
    }
    let mut end = MAX_OUTCOME_LEN;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim_end().to_owned()
}

pub(super) fn format_error_outcome(err: &ScheduleError) -> String {
    sanitize_outcome(&format!("{SCHEDULE_OUTCOME_ERROR_PREFIX}{err}"))
}
