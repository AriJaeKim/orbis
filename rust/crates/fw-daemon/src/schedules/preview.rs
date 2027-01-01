//! Read-only projections for stored schedules and local-time cadence previews.

use super::*;
use jiff::{
    Timestamp,
    civil::Weekday,
    tz::{Offset, TimeZone},
};

impl ScheduleStore {
    /// Read-only preview of an arbitrary cadence in both UTC and `time_zone`.
    /// Performs zero disk writes, zero store mutations, and zero dispatches.
    pub fn preview_cadence(
        &self,
        cadence: &ScheduleCadence,
        time_zone: &str,
        after_ms: i64,
    ) -> Result<SchedulePreview, ScheduleError> {
        preview_schedule_local_times(cadence, time_zone, after_ms, DEFAULT_PREVIEW_COUNT)
    }

    /// Read-only preview of an existing persisted schedule by ID in both UTC and `time_zone`.
    /// Performs zero disk writes, zero store mutations, and zero dispatches.
    pub fn preview_schedule(
        &self,
        id: &str,
        time_zone: &str,
        after_ms: i64,
    ) -> Result<SchedulePreview, ScheduleError> {
        let cadence = {
            let map = self.snapshot(false)?;
            map.records.get(id)
                .map(|record| record.cadence.clone())
                .ok_or_else(|| ScheduleError::NotFound(id.to_owned()))?
        };
        preview_schedule_local_times(&cadence, time_zone, after_ms, DEFAULT_PREVIEW_COUNT)
    }

    /// Read-only preview of the next `count` (clamped to `1..=MAX_PREVIEW_COUNT`)
    /// instants at which the saved schedule `schedule_id` will actually fire,
    /// as seen at `now_ms` and rendered in the schedule's own time zone (UTC).
    ///
    /// Mirrors `tick_due`: the first instant is the stored `next_run_at_ms`
    /// (even when overdue), later ones follow the cadence from the tick that
    /// fires it, and the list stops at `max_iterations`. Paused and completed
    /// schedules have no upcoming fires. Performs zero disk writes, zero store
    /// mutations, and zero dispatches.
    pub fn preview_saved(
        &self,
        schedule_id: &str,
        count: usize,
        now_ms: i64,
    ) -> Result<SavedSchedulePreview, ScheduleError> {
        let record = {
            let map = self.snapshot(false)?;
            map.records.get(schedule_id)
                .cloned()
                .ok_or_else(|| ScheduleError::NotFound(schedule_id.to_owned()))?
        };
        let (fires, halt_reason) =
            project_saved_fires(&record, count.clamp(1, MAX_PREVIEW_COUNT), now_ms);
        let occurrences = fires
            .into_iter()
            .map(|utc_ms| format_preview_occurrence(utc_ms, &TimeZone::UTC))
            .collect::<Result<Vec<_>, _>>()?;
        let (cadence, schedule_label) = normalize_preview_cadence(&record.cadence);
        let remaining_iterations = record
            .max_iterations
            .map(|max| max.saturating_sub(record.counted_runs()));
        Ok(SavedSchedulePreview {
            schedule_id: record.id,
            status: record.status,
            cadence,
            schedule_timezone: SCHEDULE_TIMEZONE_UTC_LABEL.to_owned(),
            schedule_label,
            remaining_iterations,
            halt_reason,
            occurrences,
        })
    }
}

/// Project the next `count` fire instants of `record` as `tick_due` would
/// produce them from `now_ms`, plus the cadence error (if any) that would pause
/// the schedule before the list filled up.
fn project_saved_fires(
    record: &ScheduleRecord,
    count: usize,
    now_ms: i64,
) -> (Vec<i64>, Option<String>) {
    let mut fires = Vec::with_capacity(count);
    if record.status != ScheduleStatus::Active || incidents::probing(record) {
        return (fires, None);
    }
    let Some(mut scheduled_for_ms) = record.next_run_at_ms else {
        return (fires, None);
    };
    let mut run_count = record.counted_runs();
    while fires.len() < count {
        run_count = run_count.saturating_add(1);
        if record.max_iterations.is_some_and(|max| run_count >= max) {
            fires.push(scheduled_for_ms);
            break;
        }
        // An overdue instant fires at the next tick, i.e. no earlier than `now_ms`.
        let fired_at_ms = scheduled_for_ms.max(now_ms);
        match compute_next_run_ms(&record.cadence, fired_at_ms) {
            Ok(next_ms) => {
                fires.push(scheduled_for_ms);
                scheduled_for_ms = next_ms;
            }
            // `tick_due` pauses the schedule here without firing this instant.
            Err(err) => return (fires, Some(format_error_outcome(&err))),
        }
    }
    (fires, None)
}

/// Read-only projection of a saved schedule's upcoming fires, in UTC.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SavedSchedulePreview {
    pub schedule_id: String,
    pub status: ScheduleStatus,
    pub cadence: ScheduleCadence,
    pub schedule_timezone: String,
    pub schedule_label: String,
    /// Fires left before `max_iterations` completes the schedule, when capped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_iterations: Option<u64>,
    /// Cadence error that will pause the schedule before `occurrences` filled up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub halt_reason: Option<String>,
    pub occurrences: Vec<PreviewOccurrence>,
}

/// One resolved run instant formatted in both UTC and the caller's target time zone.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct PreviewOccurrence {
    pub utc_ms: i64,
    pub utc_iso: String,
    pub utc_hm: String,
    pub local_iso: String,
    pub local_hm: String,
    pub local_day_hm: String,
    pub local_offset: String,
    pub local_offset_seconds: i32,
    pub local_abbreviation: String,
    pub is_dst: bool,
    pub display: String,
}

/// Read-only preview of upcoming UTC schedule runs rendered in a caller-supplied time zone.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct SchedulePreview {
    pub cadence: ScheduleCadence,
    pub schedule_timezone: String,
    pub schedule_label: String,
    pub local_timezone: String,
    pub clock_change_detected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_change_note: Option<String>,
    pub occurrences: Vec<PreviewOccurrence>,
}

/// Request payload for `POST /v1/schedules/preview`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulePreviewRequest {
    #[serde(default)]
    pub cadence: Option<ScheduleCadence>,
    #[serde(default)]
    pub expression: Option<String>,
    pub time_zone: String,
    #[serde(default)]
    pub after_ms: Option<i64>,
    #[serde(default)]
    pub count: Option<usize>,
}

impl SchedulePreviewRequest {
    /// Normalize the request into `(cadence, time_zone, after_ms, count)` without mutating state.
    pub fn into_parts(
        self,
    ) -> Result<(ScheduleCadence, String, Option<i64>, usize), ScheduleError> {
        let cadence = match (self.cadence, self.expression) {
            (Some(cadence), None) => cadence,
            (None, Some(expression)) => ScheduleCadence::Cron { expression },
            (Some(_), Some(_)) => {
                return Err(ScheduleError::InvalidInput(
                    "specify either cadence or expression, not both".into(),
                ));
            }
            (None, None) => {
                return Err(ScheduleError::InvalidInput(
                    "missing cadence or expression".into(),
                ));
            }
        };
        let count = self.count.unwrap_or(DEFAULT_PREVIEW_COUNT);
        Ok((cadence, self.time_zone, self.after_ms, count))
    }
}

fn parse_fixed_offset(raw: &str) -> Option<(Offset, String)> {
    let rest = raw
        .strip_prefix("UTC")
        .or_else(|| raw.strip_prefix("utc"))
        .unwrap_or(raw);
    let (sign, digits) = if let Some(r) = rest.strip_prefix('+') {
        (1i32, r)
    } else {
        (-1i32, rest.strip_prefix('-')?)
    };

    let (hours_str, mins_str) = if let Some((h, m)) = digits.split_once(':') {
        if h.len() != 2 || m.len() != 2 {
            return None;
        }
        (h, m)
    } else if digits.len() == 4 && digits.is_ascii() {
        digits.split_at(2)
    } else if (digits.len() == 1 || digits.len() == 2) && raw.len() > rest.len() {
        (digits, "00")
    } else {
        return None;
    };

    if !hours_str.bytes().all(|b| b.is_ascii_digit())
        || !mins_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let hours: u32 = hours_str.parse().ok()?;
    let mins: u32 = mins_str.parse().ok()?;
    if hours > 23 || mins > 59 {
        return None;
    }
    let total_secs = sign * (i32::try_from(hours).ok()? * 3600 + i32::try_from(mins).ok()? * 60);
    let offset = Offset::from_seconds(total_secs).ok()?;
    let label = crate::clock::format_offset(offset.seconds());
    Some((offset, label))
}

pub(super) fn parse_preview_timezone(raw: &str) -> Result<(TimeZone, String), ScheduleError> {
    let trimmed = validate_short_label(raw, "time_zone", MAX_TIMEZONE_LEN)?;
    if matches!(trimmed.as_str(), "UTC" | "utc" | "Z" | "z" | "Etc/UTC") {
        return Ok((TimeZone::UTC, SCHEDULE_TIMEZONE_UTC_LABEL.to_owned()));
    }
    if let Some((offset, label)) = parse_fixed_offset(&trimmed) {
        return Ok((TimeZone::fixed(offset), label));
    }
    if let Ok(tz) = TimeZone::get(&trimmed) {
        let canonical = tz.iana_name().unwrap_or(&trimmed).to_owned();
        return Ok((tz, canonical));
    }
    if trimmed.contains(',')
        && let Ok(tz) = TimeZone::posix(&trimmed)
    {
        return Ok((tz, trimmed));
    }
    Err(ScheduleError::invalid_input(format!(
        "unknown time_zone: {trimmed}"
    )))
}

fn weekday_abbr(wd: Weekday) -> &'static str {
    let idx = match wd {
        Weekday::Monday => 0,
        Weekday::Tuesday => 1,
        Weekday::Wednesday => 2,
        Weekday::Thursday => 3,
        Weekday::Friday => 4,
        Weekday::Saturday => 5,
        Weekday::Sunday => 6,
    };
    crate::clock::DAY_ABBR[idx]
}

fn format_utc_iso(ts: Timestamp) -> String {
    let dt = TimeZone::UTC.to_datetime(ts);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

fn format_preview_occurrence(
    utc_ms: i64,
    tz: &TimeZone,
) -> Result<PreviewOccurrence, ScheduleError> {
    let ts = Timestamp::from_millisecond(utc_ms)
        .map_err(|_| ScheduleError::InvalidInput("timestamp out of range".into()))?;
    let utc_dt = TimeZone::UTC.to_datetime(ts);
    let utc_iso = format_utc_iso(ts);
    let utc_hm = format!("{:02}:{:02}", utc_dt.hour(), utc_dt.minute());

    let info = tz.to_offset_info(ts);
    let local_offset_seconds = info.offset().seconds();
    let is_dst = info.dst().is_dst();
    let local_abbreviation = info.abbreviation().to_owned();
    let local_offset = crate::clock::format_offset(local_offset_seconds);
    let local_dt = tz.to_datetime(ts);
    let local_iso = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{local_offset}",
        local_dt.year(),
        local_dt.month(),
        local_dt.day(),
        local_dt.hour(),
        local_dt.minute(),
        local_dt.second()
    );
    let local_hm = format!("{:02}:{:02}", local_dt.hour(), local_dt.minute());
    let local_day_hm = format!("{} {local_hm}", weekday_abbr(local_dt.weekday()));
    let display = format!(
        "{:04}-{:02}-{:02} {local_hm} ({local_offset}) [{utc_hm} UTC]",
        local_dt.year(),
        local_dt.month(),
        local_dt.day()
    );

    Ok(PreviewOccurrence {
        utc_ms,
        utc_iso,
        utc_hm,
        local_iso,
        local_hm,
        local_day_hm,
        local_offset,
        local_offset_seconds,
        local_abbreviation,
        is_dst,
        display,
    })
}

fn detect_clock_change(
    occurrences: &[PreviewOccurrence],
    tz: &TimeZone,
) -> Result<(bool, Option<String>), ScheduleError> {
    if occurrences.len() < 2 {
        return Ok((false, None));
    }

    let first_pair_change = occurrences.windows(2).find(|w| {
        w[0].local_offset_seconds != w[1].local_offset_seconds || w[0].is_dst != w[1].is_dst
    });

    let first_ts = Timestamp::from_millisecond(occurrences[0].utc_ms)
        .map_err(|_| ScheduleError::InvalidInput("timestamp out of range".into()))?;
    let last_ts = Timestamp::from_millisecond(occurrences[occurrences.len() - 1].utc_ms)
        .map_err(|_| ScheduleError::InvalidInput("timestamp out of range".into()))?;
    let transition_in_span = tz
        .following(first_ts)
        .next()
        .filter(|tr| tr.timestamp() <= last_ts);

    let clock_change_detected = first_pair_change.is_some() || transition_in_span.is_some();
    if !clock_change_detected {
        return Ok((false, None));
    }

    let note = match (first_pair_change, transition_in_span) {
        (Some(pair), Some(tr)) => format!(
            "Clock change detected across previewed occurrences ({} -> {} at {})",
            pair[0].local_offset,
            pair[1].local_offset,
            format_utc_iso(tr.timestamp())
        ),
        (Some(pair), None) => format!(
            "Clock change detected across previewed occurrences ({} -> {})",
            pair[0].local_offset, pair[1].local_offset
        ),
        (None, Some(tr)) => format!(
            "Clock change detected during preview window (transition to {} at {})",
            crate::clock::format_offset(tr.offset().seconds()),
            format_utc_iso(tr.timestamp())
        ),
        (None, None) => unreachable!(),
    };

    Ok((true, Some(note)))
}

fn normalize_preview_cadence(cadence: &ScheduleCadence) -> (ScheduleCadence, String) {
    match cadence {
        ScheduleCadence::Cron { expression } => {
            let normalized = expression.split_whitespace().collect::<Vec<_>>().join(" ");
            let label = format!("UTC cron: {normalized}");
            (
                ScheduleCadence::Cron {
                    expression: normalized,
                },
                label,
            )
        }
        ScheduleCadence::Interval { interval_secs } => (
            ScheduleCadence::Interval {
                interval_secs: *interval_secs,
            },
            format!("UTC interval: every {interval_secs}s"),
        ),
    }
}

/// Read-only preview of the next `count` occurrences for `cadence` (evaluated in UTC)
/// formatted in both UTC and the caller-supplied `time_zone` / offset schedule.
pub fn preview_schedule_local_times(
    cadence: &ScheduleCadence,
    time_zone: &str,
    after_ms: i64,
    count: usize,
) -> Result<SchedulePreview, ScheduleError> {
    if count == 0 || count > MAX_PREVIEW_COUNT {
        return Err(ScheduleError::invalid_input(format!(
            "preview count must be 1..={MAX_PREVIEW_COUNT}"
        )));
    }
    let (tz, local_timezone) = parse_preview_timezone(time_zone)?;
    let (normalized_cadence, schedule_label) = normalize_preview_cadence(cadence);

    let mut occurrences = Vec::with_capacity(count);
    let mut cursor = after_ms;
    for _ in 0..count {
        let next_ms = compute_next_run_ms(&normalized_cadence, cursor)?;
        occurrences.push(format_preview_occurrence(next_ms, &tz)?);
        cursor = next_ms;
    }

    let (clock_change_detected, clock_change_note) = detect_clock_change(&occurrences, &tz)?;
    Ok(SchedulePreview {
        cadence: normalized_cadence,
        schedule_timezone: SCHEDULE_TIMEZONE_UTC_LABEL.to_owned(),
        schedule_label,
        local_timezone,
        clock_change_detected,
        clock_change_note,
        occurrences,
    })
}

/// Read-only preview of the next 3 occurrences of a 5-field UTC cron expression
/// formatted in both UTC and `time_zone`.
pub fn preview_cron_local_times(
    expression: &str,
    time_zone: &str,
    after_ms: i64,
) -> Result<SchedulePreview, ScheduleError> {
    let cadence = ScheduleCadence::Cron {
        expression: expression.to_owned(),
    };
    preview_schedule_local_times(&cadence, time_zone, after_ms, DEFAULT_PREVIEW_COUNT)
}
