//! Calendar arithmetic in the ledger's time zone (config.json `timezone`).
//!
//! jiff supplies the zone's UTC offsets; civil fields are derived here so the
//! formatted values match the Python daemon's `isoformat(timespec='seconds')`.
use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike};
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use std::time::{SystemTime, UNIX_EPOCH};

/// The ledger's default zone (`usage_ledger.DEFAULTS['timezone']`).
pub(crate) const DEFAULT_ZONE: &str = "America/Los_Angeles";
/// 9999-12-31T23:59:59Z, the last instant the calendar helpers render.
const MAX_EPOCH: f64 = 253_402_300_799.0;
const DAY_S: i64 = 86_400;
pub(crate) const DAY_ABBR: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Unix seconds now; 0 when the system clock is before the epoch.
pub(crate) fn epoch_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Local calendar fields of one instant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Local {
    /// Days from 1970-01-01 to the local date.
    pub days: i64,
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    /// 0 = Monday ... 6 = Sunday, as in config.json `reset_weekday` and `work_days`.
    pub weekday: u8,
    /// Seconds east of UTC.
    pub offset: i32,
}

fn civil_from_days(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year as i32, month as u8, day as u8)
}

/// 0 = Monday ... 6 = Sunday for a day count from 1970-01-01 (a Thursday).
pub(crate) fn weekday_of(days: i64) -> u8 {
    (days + 3).rem_euclid(7) as u8
}

/// Format a UTC offset in seconds as `±HH:MM` (or `±HH:MM:SS` if sub-minute).
pub(crate) fn format_offset(offset: i32) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let off = offset.unsigned_abs();
    let mut out = format!("{sign}{:02}:{:02}", off / 3600, off % 3600 / 60);
    if !off.is_multiple_of(60) {
        out.push_str(&format!(":{:02}", off % 60));
    }
    out
}

#[derive(Clone, Debug)]
pub(crate) struct Zone(TimeZone);

impl Zone {
    /// The named IANA zone, or `None` when the name is unknown to the zone database.
    pub(crate) fn get(name: &str) -> Option<Self> {
        TimeZone::get(name.trim()).ok().map(Self)
    }

    pub(crate) fn utc() -> Self {
        Self(TimeZone::UTC)
    }

    /// The configured zone; an unusable name falls back to the ledger default, then UTC.
    pub(crate) fn configured(name: Option<&str>) -> Self {
        name.and_then(Self::get)
            .or_else(|| Self::get(DEFAULT_ZONE))
            .unwrap_or_else(Self::utc)
    }

    pub(crate) fn local(&self, epoch: f64) -> Option<Local> {
        if !(0.0..=MAX_EPOCH).contains(&epoch) {
            return None;
        }
        let secs = epoch.floor() as i64;
        let offset = self
            .0
            .to_offset(Timestamp::from_second(secs).ok()?)
            .seconds();
        let shifted = secs + i64::from(offset);
        let days = shifted.div_euclid(DAY_S);
        let sod = shifted.rem_euclid(DAY_S);
        let (year, month, day) = civil_from_days(days);
        Some(Local {
            days,
            year,
            month,
            day,
            hour: (sod / 3600) as u8,
            minute: (sod % 3600 / 60) as u8,
            second: (sod % 60) as u8,
            weekday: weekday_of(days),
            offset,
        })
    }

    /// Unix seconds of `hour`:00 local on the date `days` after 1970-01-01. A wall
    /// time skipped or repeated by a clock change resolves like Python's zoneinfo
    /// default (the earlier offset).
    pub(crate) fn at(&self, days: i64, hour: u8) -> Option<f64> {
        let (year, month, day) = civil_from_days(days);
        let dt = DateTime::new(
            i16::try_from(year).ok()?,
            month as i8,
            day as i8,
            i8::try_from(hour).ok()?,
            0,
            0,
            0,
        )
        .ok()?;
        let zoned = self.0.to_zoned_datetime(dt).ok()?;
        Some(zoned.timestamp().as_second() as f64)
    }

    /// A ledger timestamp may carry an explicit offset or use the configured local time.
    pub(crate) fn parse(&self, text: &str) -> Option<f64> {
        if let Ok(at) = chrono::DateTime::parse_from_rfc3339(text) {
            return Some(at.timestamp() as f64 + f64::from(at.timestamp_subsec_nanos()) / 1e9);
        }
        // RFC 3339 requires seconds; the ledger also writes minute-precision ISO times.
        for format in [
            "%Y-%m-%dT%H:%M%:z",
            "%Y-%m-%d %H:%M%:z",
            "%Y-%m-%dT%H:%M:%S%.f%:z",
            "%Y-%m-%d %H:%M:%S%.f%:z",
        ] {
            if let Ok(at) = chrono::DateTime::parse_from_str(text, format) {
                return Some(at.timestamp() as f64 + f64::from(at.timestamp_subsec_nanos()) / 1e9);
            }
        }
        let local = [
            "%Y-%m-%dT%H:%M:%S%.f",
            "%Y-%m-%d %H:%M:%S%.f",
            "%Y-%m-%dT%H:%M",
            "%Y-%m-%d %H:%M",
        ]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(text, format).ok())
        .or_else(|| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        })?;
        let dt = DateTime::new(
            local.year().try_into().ok()?,
            local.month().try_into().ok()?,
            local.day().try_into().ok()?,
            local.hour().try_into().ok()?,
            local.minute().try_into().ok()?,
            local.second().try_into().ok()?,
            local.nanosecond().try_into().ok()?,
        )
        .ok()?;
        let stamp = self.0.to_zoned_datetime(dt).ok()?.timestamp();
        Some(stamp.as_second() as f64 + f64::from(stamp.subsec_nanosecond()) / 1e9)
    }

    /// Wall-clock difference, as used by Python when both times share this zone.
    pub(crate) fn wall_seconds(&self, start: f64, end: f64) -> Option<f64> {
        Some(end - start + f64::from(self.local(end)?.offset - self.local(start)?.offset))
    }

    /// `YYYY-MM-DDTHH:MM:SS+HH:MM`, like Python `isoformat(timespec='seconds')`.
    pub(crate) fn iso(&self, epoch: f64) -> Option<String> {
        let t = self.local(epoch)?;
        let offset = format_offset(t.offset);
        Some(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{offset}",
            t.year, t.month, t.day, t.hour, t.minute, t.second
        ))
    }

    /// `HH:MM` local.
    pub(crate) fn hm(&self, epoch: f64) -> Option<String> {
        let t = self.local(epoch)?;
        Some(format!("{:02}:{:02}", t.hour, t.minute))
    }

    /// `Fri 14:00` local, like Python `%a %H:%M`.
    pub(crate) fn day_hm(&self, epoch: f64) -> Option<String> {
        let t = self.local(epoch)?;
        Some(format!(
            "{} {:02}:{:02}",
            DAY_ABBR[usize::from(t.weekday)],
            t.hour,
            t.minute
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-04T22:00:00Z: a Friday, 14:00 in Los Angeles (PST, UTC-8).
    const FRI_14_LA: f64 = 1_796_421_600.0;

    #[test]
    fn local_fields_follow_the_zone_offset() {
        let la = Zone::get("America/Los_Angeles").unwrap();
        let t = la.local(FRI_14_LA).unwrap();
        assert_eq!(
            (t.year, t.month, t.day, t.hour, t.minute, t.second),
            (2026, 12, 4, 14, 0, 0)
        );
        assert_eq!((t.weekday, t.offset), (4, -8 * 3600));
        assert_eq!(la.iso(FRI_14_LA).unwrap(), "2026-12-04T14:00:00-08:00");
        assert_eq!(la.day_hm(FRI_14_LA).unwrap(), "Fri 14:00");
        assert_eq!(la.hm(FRI_14_LA + 1859.9).unwrap(), "14:30");
        assert_eq!(
            Zone::utc().iso(FRI_14_LA).unwrap(),
            "2026-12-04T22:00:00+00:00"
        );
        // Summer time: PDT is UTC-7.
        let july = la.local(1_783_000_800.0).unwrap();
        assert_eq!(july.offset, -7 * 3600);
        // A half-hour zone east of UTC.
        let kolkata = Zone::get("Asia/Kolkata").unwrap();
        assert_eq!(kolkata.iso(FRI_14_LA).unwrap(), "2026-12-05T03:30:00+05:30");
    }

    #[test]
    fn wall_time_round_trips_and_days_cross_clock_changes() {
        let la = Zone::get("America/Los_Angeles").unwrap();
        let t = la.local(FRI_14_LA).unwrap();
        assert_eq!(la.at(t.days, 14).unwrap(), FRI_14_LA);
        // 2026-03-08 is the US spring-forward day: 23 hours long.
        let spring = la
            .local(la.at(t.days, 0).unwrap() - 271.0 * 86_400.0)
            .unwrap();
        assert_eq!((spring.year, spring.month, spring.day), (2026, 3, 8));
        let len = la.at(spring.days + 1, 0).unwrap() - la.at(spring.days, 0).unwrap();
        assert_eq!(len, 23.0 * 3600.0);
    }

    #[test]
    fn unknown_zone_and_unrenderable_instants_stay_unknown() {
        assert!(Zone::get("Not/AZone").is_none());
        let fallback = Zone::configured(Some("Not/AZone"));
        assert_eq!(fallback.local(FRI_14_LA).unwrap().hour, 14);
        for bad in [f64::NAN, f64::INFINITY, -1.0, 1e15] {
            assert!(Zone::utc().local(bad).is_none(), "{bad}");
            assert!(Zone::utc().iso(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn weekday_counts_from_monday() {
        assert_eq!(weekday_of(0), 3); // 1970-01-01 was a Thursday
        assert_eq!(weekday_of(4), 0);
        assert_eq!(weekday_of(-1), 2);
    }
}
