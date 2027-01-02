//! UTC cron parsing and next-fire calculations for both cadence kinds.

use super::*;
use chrono::{DateTime, Datelike, Utc};
use fw_core::scheduler::{ScheduleKind, ScheduledJob, next_daily_occurrence_utc_ms};

// Gregorian dates and weekdays repeat every 400 years (146,097 days). Searching
// that cycle proves a cron date is impossible without an unbounded loop, while
// still allowing sparse dates such as February 29 to reach their next match.
const MAX_CRON_SEARCH_DAYS: i64 = 400 * 365 + 97;

#[derive(Clone, Debug)]
struct CronField {
    allowed: Vec<bool>,
    min: u32,
}

fn parse_ascii_u32(raw: &str) -> Option<u32> {
    (!raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()))
        .then(|| raw.parse::<u32>().ok())
        .flatten()
}

impl CronField {
    fn parse(raw: &str, min: u32, max: u32) -> Result<Self, ScheduleError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ScheduleError::InvalidInput("empty cron field".into()));
        }
        let len = (max - min + 1) as usize;
        let mut allowed = vec![false; len];

        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(ScheduleError::invalid_input(format!(
                    "invalid cron part: {raw}"
                )));
            }
            let (range_part, step) = match part.split_once('/') {
                Some((lhs, rhs)) => {
                    let s: u32 = parse_ascii_u32(rhs).ok_or_else(|| {
                        ScheduleError::invalid_input(format!("invalid cron step: {part}"))
                    })?;
                    if s == 0 || s > max.max(1) {
                        return Err(ScheduleError::invalid_input(format!(
                            "cron step out of range: {part}"
                        )));
                    }
                    (lhs, s)
                }
                None => (part, 1),
            };

            let (start, end) = if range_part == "*" {
                (min, max)
            } else if let Some((a, b)) = range_part.split_once('-') {
                let s: u32 = parse_ascii_u32(a).ok_or_else(|| {
                    ScheduleError::invalid_input(format!("invalid cron range start: {part}"))
                })?;
                let e: u32 = parse_ascii_u32(b).ok_or_else(|| {
                    ScheduleError::invalid_input(format!("invalid cron range end: {part}"))
                })?;
                if s < min || e > max || s > e {
                    return Err(ScheduleError::invalid_input(format!(
                        "cron range out of bounds: {part}"
                    )));
                }
                (s, e)
            } else {
                let v: u32 = parse_ascii_u32(range_part).ok_or_else(|| {
                    ScheduleError::invalid_input(format!("invalid cron value: {part}"))
                })?;
                if v < min || v > max {
                    return Err(ScheduleError::invalid_input(format!(
                        "cron value out of bounds: {part}"
                    )));
                }
                if part.contains('/') {
                    // Sunday 7 is an alias, not an extra day in an open-ended
                    // weekday step. Explicit ranges may still end at 7.
                    let end = if (min, max) == (0, 7) && v < 7 { 6 } else { max };
                    (v, end)
                } else {
                    (v, v)
                }
            };

            let mut cur = start;
            while cur <= end {
                allowed[(cur - min) as usize] = true;
                match cur.checked_add(step) {
                    Some(next) => cur = next,
                    None => break,
                }
            }
        }

        if !allowed.iter().any(|&v| v) {
            return Err(ScheduleError::invalid_input(format!(
                "cron field matches nothing: {raw}"
            )));
        }

        Ok(Self { allowed, min })
    }

    fn matches(&self, value: u32) -> bool {
        value >= self.min
            && self
                .allowed
                .get((value - self.min) as usize)
                .copied()
                .unwrap_or(false)
    }
}

#[derive(Clone, Debug)]
pub struct ParsedCron {
    minute: CronField,
    hour: CronField,
    day: CronField,
    month: CronField,
    weekday: CronField,
    either_day_matches: bool,
}

impl ParsedCron {
    pub fn parse(expr: &str) -> Result<Self, ScheduleError> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(ScheduleError::InvalidInput(
                "cron expression must have exactly 5 fields".into(),
            ));
        }
        // Expand ranges and steps before folding Sunday 7 into Sunday 0.
        let mut weekday = CronField::parse(fields[4], 0, 7)?;
        weekday.allowed[0] |= weekday.matches(7);
        Ok(Self {
            minute: CronField::parse(fields[0], 0, 59)?,
            hour: CronField::parse(fields[1], 0, 23)?,
            day: CronField::parse(fields[2], 1, 31)?,
            month: CronField::parse(fields[3], 1, 12)?,
            weekday,
            // Vixie cron treats a leading star (including */n) as a wildcard.
            either_day_matches: !fields[2].starts_with('*') && !fields[4].starts_with('*'),
        })
    }

    /// Return the next UTC timestamp strictly after `after_ms` matching this cron expression.
    pub fn next_after_ms(&self, after_ms: i64) -> Result<i64, ScheduleError> {
        let first_day = after_ms.div_euclid(1000).div_euclid(86_400);
        for day_offset in 0..=MAX_CRON_SEARCH_DAYS {
            let Some(day_secs) = first_day
                .checked_add(day_offset)
                .and_then(|day| day.checked_mul(86_400))
            else {
                break;
            };
            let Some(date) = DateTime::<Utc>::from_timestamp(day_secs, 0) else {
                break;
            };
            let dow = date.weekday().num_days_from_sunday();
            let dom_matches = self.day.matches(date.day());
            let dow_matches = self.weekday.matches(dow);
            let day_matches = if self.either_day_matches {
                dom_matches || dow_matches
            } else {
                dom_matches && dow_matches
            };
            if !self.month.matches(date.month()) || !day_matches {
                continue;
            }

            for hour in 0..24 {
                if !self.hour.matches(hour) {
                    continue;
                }
                for minute in 0..60 {
                    if !self.minute.matches(minute) {
                        continue;
                    }
                    let candidate_secs = day_secs + i64::from(hour * 3600 + minute * 60);
                    if let Some(candidate_ms) = candidate_secs.checked_mul(1000)
                        && candidate_ms > after_ms
                    {
                        return Ok(candidate_ms);
                    }
                }
            }
        }
        Err(ScheduleError::InvalidInput(
            "cron expression has no firing time within 400 Gregorian years".into(),
        ))
    }
}

/// A plain `M H * * *` expression as a core daily job. Any other form is `None`.
pub(super) fn daily_job(expression: &str) -> Option<ScheduledJob> {
    let mut fields = expression.split_ascii_whitespace();
    let minute = u8::try_from(parse_ascii_u32(fields.next()?)?).ok().filter(|minute| *minute < 60)?;
    let hour = u8::try_from(parse_ascii_u32(fields.next()?)?).ok().filter(|hour| *hour < 24)?;
    fields.eq(["*"; 3]).then(|| ScheduledJob {
        id: String::new(),
        title: String::new(),
        kind: ScheduleKind::Daily { hour, minute },
        enabled: true,
        last_run_epoch_s: None,
        prompt: String::new(),
    })
}

/// First daily occurrence strictly after `after_ms`. `None` before 1970.
fn next_daily_after_ms(job: &ScheduledJob, after_ms: i64) -> Option<i64> {
    // The core search includes its start, so begin at the next whole second.
    let from_s = after_ms.div_euclid(1000).checked_add(1)?;
    next_daily_occurrence_utc_ms(job, u64::try_from(from_s).ok()?)
}

pub(super) fn compute_next_run_ms(
    cadence: &ScheduleCadence,
    after_ms: i64,
) -> Result<i64, ScheduleError> {
    match cadence {
        ScheduleCadence::Interval { interval_secs } => {
            if *interval_secs < MIN_INTERVAL_SECS || *interval_secs > MAX_INTERVAL_SECS {
                return Err(ScheduleError::invalid_input(format!(
                    "interval_secs must be between {MIN_INTERVAL_SECS} and {MAX_INTERVAL_SECS}"
                )));
            }
            let delta_ms = i64::try_from(*interval_secs)
                .ok()
                .and_then(|s| s.checked_mul(1000))
                .ok_or_else(|| ScheduleError::InvalidInput("interval overflow".into()))?;
            after_ms
                .checked_add(delta_ms)
                .ok_or_else(|| ScheduleError::InvalidInput("timestamp overflow".into()))
        }
        ScheduleCadence::Cron { expression } => {
            let parsed = ParsedCron::parse(expression)?;
            match daily_job(expression).and_then(|job| next_daily_after_ms(&job, after_ms)) {
                Some(next_ms) => Ok(next_ms),
                None => parsed.next_after_ms(after_ms),
            }
        }
    }
}
