//! `fleet-watch status --check-ready [--max-snapshot-age SECONDS]`
//!
//! Strict headless readiness probe matching `usage_watch.py status --check-ready`:
//! ready only when `<skill-dir>/daemon/status.json` holds a valid, timezone-aware
//! `snapshot_at` no older than the allowed age. There is deliberately no fallback to
//! `updated_at`, so a live heartbeat over a stale snapshot is never reported ready.
//!
//! `tests/fixtures/status_ready/cases.json` (repository root) holds the cases both CLIs are
//! tested against; `tests/check_ready_contract.rs` runs them here.

use std::path::Path;

use chrono::{DateTime, FixedOffset, Utc};
use serde_json::{json, Map, Value};

use crate::json_strict;
use crate::path_safety;
use crate::status::{parse_zoned_iso, MAX_SOURCE_BYTES};

pub const READY_SCHEMA: &str = "fleet-watch.status-ready/1";
pub const READY_DEFAULT_MAX_AGE_S: f64 = 300.0;
/// Clock skew allowed before a `snapshot_at` in the future fails closed.
pub const READY_FUTURE_TOLERANCE_S: f64 = 5.0;
pub const MAX_SNAPSHOT_AGE_FLAG: &str = "--max-snapshot-age";

pub const REASON_OK: &str = "ok";
pub const REASON_STATUS_UNREADABLE: &str = "status_missing_or_unreadable";
pub const REASON_SNAPSHOT_MISSING: &str = "snapshot_at_missing";
pub const REASON_SNAPSHOT_INVALID: &str = "snapshot_at_invalid";
pub const REASON_SNAPSHOT_FUTURE: &str = "snapshot_at_in_future";
pub const REASON_SNAPSHOT_STALE: &str = "snapshot_stale";

pub struct ReadyOutcome {
    pub exit_code: i32,
    pub json_output: Value,
    pub text_output: String,
}

/// Parse `--max-snapshot-age`: a finite number of seconds strictly greater than 0.
pub fn parse_max_snapshot_age(raw: &str) -> Result<f64, String> {
    let value: f64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("{MAX_SNAPSHOT_AGE_FLAG}: {raw:?} is not a number of seconds"))?;
    if !value.is_finite() || value <= 0.0 {
        return Err(format!(
            "{MAX_SNAPSHOT_AGE_FLAG}: {raw:?} must be a finite number of seconds greater than 0"
        ));
    }
    Ok(value)
}

fn load_status(skill_dir: &Path) -> Option<Map<String, Value>> {
    let root = match path_safety::prepare_safe_path(skill_dir, true) {
        Ok((root, true)) => root,
        _ => return None,
    };
    let path = root.join("daemon").join("status.json");
    let bytes = path_safety::read_bytes_safe(&path, Some(&root), MAX_SOURCE_BYTES).ok()?;
    json_strict::parse_object_strict(&bytes).ok()
}

fn age_seconds(now: DateTime<Utc>, then: DateTime<Utc>) -> f64 {
    let diff = now.signed_duration_since(then);
    diff.num_seconds() as f64 + f64::from(diff.subsec_nanos()) / 1e9
}

/// Pure readiness evaluation over an already-loaded `status.json` object.
pub fn evaluate_ready(
    status: Option<&Map<String, Value>>,
    now: DateTime<FixedOffset>,
    max_age_s: f64,
) -> Value {
    let mut ready = false;
    let mut snapshot_at = Value::Null;
    let mut snapshot_age = Value::Null;
    let reason = match status {
        None => REASON_STATUS_UNREADABLE,
        Some(map) => match map.get("snapshot_at") {
            Some(Value::String(raw)) => {
                snapshot_at = Value::String(raw.clone());
                match parse_zoned_iso(raw) {
                    None => REASON_SNAPSHOT_INVALID,
                    Some(dt) => {
                        let age = age_seconds(now.with_timezone(&Utc), dt.with_timezone(&Utc));
                        snapshot_age = json!(age);
                        if age < -READY_FUTURE_TOLERANCE_S {
                            REASON_SNAPSHOT_FUTURE
                        } else if age > max_age_s {
                            REASON_SNAPSHOT_STALE
                        } else {
                            ready = true;
                            REASON_OK
                        }
                    }
                }
            }
            _ => REASON_SNAPSHOT_MISSING,
        },
    };
    json!({
        "schema": READY_SCHEMA,
        "ready": ready,
        "ready_reason": reason,
        "snapshot_at": snapshot_at,
        "snapshot_age_s": snapshot_age,
        "max_snapshot_age_s": max_age_s,
        "checked_at": now.to_rfc3339(),
    })
}

pub fn ready_text(doc: &Value) -> String {
    let ready = doc["ready"].as_bool() == Some(true);
    let reason = doc["ready_reason"].as_str().unwrap_or(REASON_STATUS_UNREADABLE);
    format!("{}: {reason}", if ready { "ready" } else { "not ready" })
}

pub fn run_ready(skill_dir: &Path, now: DateTime<FixedOffset>, max_age_s: f64) -> ReadyOutcome {
    let status = load_status(skill_dir);
    let doc = evaluate_ready(status.as_ref(), now, max_age_s);
    let exit_code = if doc["ready"].as_bool() == Some(true) {
        crate::EXIT_OK
    } else {
        crate::EXIT_ERROR
    };
    let text_output = ready_text(&doc);
    ReadyOutcome {
        exit_code,
        json_output: doc,
        text_output,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-12-04T17:00:00+00:00";

    fn now() -> DateTime<FixedOffset> {
        parse_zoned_iso(NOW).unwrap()
    }

    fn status_with(snapshot: Value) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("updated_at".to_owned(), json!(NOW));
        m.insert("snapshot_at".to_owned(), snapshot);
        m
    }

    fn reason(doc: &Value) -> (&str, bool) {
        (doc["ready_reason"].as_str().unwrap(), doc["ready"].as_bool().unwrap())
    }

    #[test]
    fn fresh_snapshot_is_ready() {
        let st = status_with(json!("2026-12-04T16:59:30+00:00"));
        let doc = evaluate_ready(Some(&st), now(), READY_DEFAULT_MAX_AGE_S);
        assert_eq!(reason(&doc), (REASON_OK, true));
        assert_eq!(doc["snapshot_age_s"].as_f64(), Some(30.0));
        assert_eq!(doc["max_snapshot_age_s"].as_f64(), Some(300.0));
        assert_eq!(doc["checked_at"], NOW);
        assert_eq!(doc["schema"], READY_SCHEMA);
    }

    #[test]
    fn zulu_and_offset_forms_accepted() {
        for raw in ["2026-12-04T16:59:30Z", "2026-12-04T09:59:30-07:00", "2026-12-04T16:59:30.250+00:00"] {
            let st = status_with(json!(raw));
            assert_eq!(reason(&evaluate_ready(Some(&st), now(), 300.0)), (REASON_OK, true), "{raw}");
        }
    }

    #[test]
    fn stale_snapshot_ignores_fresh_updated_at() {
        let st = status_with(json!("2026-12-04T16:50:00+00:00"));
        assert_eq!(reason(&evaluate_ready(Some(&st), now(), 300.0)), (REASON_SNAPSHOT_STALE, false));
        assert_eq!(reason(&evaluate_ready(Some(&st), now(), 900.0)), (REASON_OK, true));
    }

    #[test]
    fn boundary_age_equal_to_max_is_ready() {
        let st = status_with(json!("2026-12-04T16:55:00+00:00"));
        assert_eq!(reason(&evaluate_ready(Some(&st), now(), 300.0)), (REASON_OK, true));
        assert_eq!(reason(&evaluate_ready(Some(&st), now(), 299.5)), (REASON_SNAPSHOT_STALE, false));
    }

    #[test]
    fn missing_or_non_string_snapshot_never_falls_back() {
        let mut st = status_with(json!(null));
        st.remove("snapshot_at");
        assert_eq!(reason(&evaluate_ready(Some(&st), now(), 300.0)), (REASON_SNAPSHOT_MISSING, false));
        for bad in [json!(null), json!(123), json!(true), json!({}), json!([])] {
            let st = status_with(bad.clone());
            let doc = evaluate_ready(Some(&st), now(), 300.0);
            assert_eq!(reason(&doc), (REASON_SNAPSHOT_MISSING, false), "{bad}");
            assert!(doc["snapshot_at"].is_null());
        }
    }

    #[test]
    fn naive_or_garbage_snapshot_is_invalid() {
        for raw in ["garbage", "2026-12-04T16:59:00", "2026-12-04 16:59:00", "", "  "] {
            let st = status_with(json!(raw));
            let doc = evaluate_ready(Some(&st), now(), 300.0);
            assert_eq!(reason(&doc), (REASON_SNAPSHOT_INVALID, false), "{raw:?}");
            assert_eq!(doc["snapshot_at"], raw);
            assert!(doc["snapshot_age_s"].is_null());
        }
    }

    #[test]
    fn future_skew_tolerance() {
        let near = status_with(json!("2026-12-04T17:00:05+00:00"));
        assert_eq!(reason(&evaluate_ready(Some(&near), now(), 300.0)), (REASON_OK, true));
        let far = status_with(json!("2026-12-04T17:00:06+00:00"));
        assert_eq!(reason(&evaluate_ready(Some(&far), now(), 300.0)), (REASON_SNAPSHOT_FUTURE, false));
    }

    #[test]
    fn unreadable_status_fails_closed() {
        let doc = evaluate_ready(None, now(), 300.0);
        assert_eq!(reason(&doc), (REASON_STATUS_UNREADABLE, false));
        assert_eq!(ready_text(&doc), "not ready: status_missing_or_unreadable");
    }

    #[test]
    fn max_snapshot_age_parsing() {
        assert_eq!(parse_max_snapshot_age("300"), Ok(300.0));
        assert_eq!(parse_max_snapshot_age("30.5"), Ok(30.5));
        assert_eq!(parse_max_snapshot_age("1e-3"), Ok(0.001));
        for bad in ["0", "-0", "-5", "nan", "NaN", "inf", "-inf", "infinity", "abc", "", " ", "1e999"] {
            let err = parse_max_snapshot_age(bad).unwrap_err();
            assert!(err.contains(MAX_SNAPSHOT_AGE_FLAG), "{bad}: {err}");
        }
    }
}
