// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! HTTP validators, fixed internal error responses and per-connection heartbeat timing.
#![forbid(unsafe_code)]

use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use std::time::{Duration, Instant};

pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
pub(crate) const HTTP_DATE: &str = "%a, %d %b %Y %T GMT";
const INTERNAL_SERVER_ERROR: u16 = 500;

/// An internal failure always has the same wire representation.
pub fn internal_error_response() -> crate::http::Response {
    crate::http::error(INTERNAL_SERVER_ERROR, "internal_error")
}

/// Weak comparison for an existing selected representation (RFC 9110 ?13.1.2).
pub fn none_match(header: &str, current: &str) -> bool {
    let mut list = header.trim_matches([' ', '\t']);
    if list == "*" {
        return true;
    }
    let current = current.strip_prefix("W/").unwrap_or(current);
    let mut matched = false;
    while !list.is_empty() {
        // Empty list elements can be ignored. Commas inside a tag are opaque data.
        if let Some(rest) = list.strip_prefix(',') {
            list = rest.trim_start_matches([' ', '\t']);
            continue;
        }
        let tag = list.strip_prefix("W/").unwrap_or(list);
        let Some((opaque, rest)) = tag.strip_prefix('"').and_then(|s| s.split_once('"')) else {
            return false;
        };
        if opaque.bytes().any(|b| b <= b' ' || b == 0x7f) {
            return false;
        }
        matched |= current == &tag[..tag.len() - rest.len()];
        list = rest.trim_start_matches([' ', '\t']);
        if !list.is_empty() && !list.starts_with(',') {
            return false;
        }
    }
    matched
}

fn parse_date(value: &str, year: i32) -> Option<NaiveDateTime> {
    const ASCTIME: &str = "%a %b %e %T %Y";
    for fmt in [HTTP_DATE, ASCTIME] {
        if let Ok(date) = NaiveDateTime::parse_from_str(value, fmt)
            && date.format(fmt).to_string() == value
        {
            return Some(date);
        }
    }
    // RFC 850 uses a two-digit year. Resolve its century before checking the weekday.
    let (prefix, rest) = value.rsplit_once('-')?;
    let (short_year, time) = rest.split_once(' ')?;
    if short_year.len() != 2 || !short_year.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    const CENTURY: i32 = 100;
    const FUTURE_WINDOW: i32 = 50;
    let upper = year + FUTURE_WINDOW;
    let full_year = upper - (upper - short_year.parse::<i32>().ok()?).rem_euclid(CENTURY);
    let expanded = format!("{prefix}-{full_year} {time}");
    let fmt = "%A, %d-%b-%Y %T GMT";
    let date = NaiveDateTime::parse_from_str(&expanded, fmt).ok()?;
    (date.format(fmt).to_string() == expanded).then_some(date)
}

/// Evaluate GET/HEAD revalidation on a representation that would otherwise return 200.
/// Compare HTTP dates at whole-second precision. Any If-None-Match suppresses the date test.
pub fn not_modified(
    etag: &str,
    modified: Option<DateTime<Utc>>,
    if_none_match: Option<&str>,
    if_modified_since: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    if let Some(tags) = if_none_match {
        return none_match(tags, etag);
    }
    modified
        .zip(if_modified_since.and_then(|v| parse_date(v, now.year())))
        .is_some_and(|(mtime, since)| mtime.timestamp() <= since.and_utc().timestamp())
}

/// Reserve a due heartbeat before attempting I/O. A failed attempt starts a new interval.
pub fn reserve_heartbeat(last: &mut Instant, now: Instant, interval: Option<Duration>) -> bool {
    if interval.is_some_and(|window| now.saturating_duration_since(*last) >= window) {
        *last = now;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weak_comparison_parses_quoted_commas_and_validates_the_entire_list() {
        let current = r#"W/"a,b""#;
        for hit in ["*", r#""a,b""#, r#", W/"other", "a,b", "#] {
            assert!(none_match(hit, current), "{hit}");
        }
        for miss in [
            "",
            r#""A,B""#,
            r#""a","b""#,
            r#""a,b", *"#,
            r#"w/"a,b""#,
            r#""a,b"junk"#,
        ] {
            assert!(!none_match(miss, current), "{miss}");
        }
    }

    #[test]
    fn date_conditions_have_second_precision_and_yield_to_any_etag_header() {
        let modified: DateTime<Utc> = "1994-11-06T08:49:37.900Z".parse().unwrap();
        let evaluate = |tags, date, mtime| not_modified(r#""v1""#, mtime, tags, date, modified);
        let equal = Some("Sun, 06 Nov 1994 08:49:37 GMT");
        for date in [
            equal,
            Some("Sunday, 06-Nov-94 08:49:37 GMT"),
            Some("Sun Nov  6 08:49:37 1994"),
            Some("Sun, 06 Nov 1994 08:49:38 GMT"),
        ] {
            assert!(evaluate(None, date, Some(modified)));
        }
        for date in [
            None,
            Some("bad"),
            Some("Sun, 06 Nov 1994 08:49:36 GMT"),
            Some("Sun, 31 Feb 1994 08:49:37 GMT"),
        ] {
            assert!(!evaluate(None, date, Some(modified)));
        }
        assert!(!evaluate(None, equal, None));
        for miss in ["", "bad", r#""v0""#] {
            assert!(!evaluate(Some(miss), equal, Some(modified)));
        }
        assert!(evaluate(Some(r#"W/"v1""#), Some("bad"), None));
    }

    #[test]
    fn internal_response_has_only_the_public_error_code() {
        let response = internal_error_response();
        assert_eq!(response.status, INTERNAL_SERVER_ERROR);
        let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"schema_version":crate::http::SCHEMA_VERSION,"error":{"code":"internal_error"}})
        );
    }

    #[test]
    fn activity_and_failed_attempts_restart_the_idle_window() {
        let start = Instant::now();
        let interval = Some(HEARTBEAT_INTERVAL);
        let tick = Duration::from_millis(1);
        let mut last = start + tick; // A data frame was just sent.
        assert!(!reserve_heartbeat(
            &mut last,
            start + HEARTBEAT_INTERVAL,
            interval
        ));
        let due = last + HEARTBEAT_INTERVAL;
        assert!(reserve_heartbeat(&mut last, due, interval));
        // The writer fails here. No success callback is necessary.
        assert!(!reserve_heartbeat(
            &mut last,
            due + HEARTBEAT_INTERVAL - tick,
            interval
        ));
        assert!(reserve_heartbeat(
            &mut last,
            due + HEARTBEAT_INTERVAL,
            interval
        ));
        assert!(!reserve_heartbeat(
            &mut last,
            due + HEARTBEAT_INTERVAL * 3,
            None
        ));
    }
}
