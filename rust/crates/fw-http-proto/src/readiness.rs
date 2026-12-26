use crate::{
    MAX_SNAPSHOT_DEPTH, MILLIS_PER_SECOND, PACING_FIELDS, PRIVATE_KEYS, READY_DEFAULT_MAX_AGE_S,
    READY_FUTURE_TOLERANCE_S, READY_MAX_AGE_PARAM,
};
use chrono::{DateTime, Utc};
use fw_core::secrets;
use serde_json::{Map, Value};
pub fn hidden_key(key: &str) -> bool {
    secrets::is_forbidden_secret_field(key)
        || secrets::looks_like_raw_secret(key, false)
        || PRIVATE_KEYS.iter().any(|k| k.eq_ignore_ascii_case(key))
}

/// Remove credential-like keys at every depth (any casing or separator style,
/// e.g. `x-api-key`, `accessToken`, `headers`), redact string values that carry
/// raw secrets or URL credentials, and bound nesting.
pub fn sanitize(value: &Value) -> Value {
    fn walk(value: &Value, depth: usize) -> Value {
        if depth >= MAX_SNAPSHOT_DEPTH {
            return Value::Null;
        }
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(k, _)| !hidden_key(k))
                    .map(|(k, v)| (k.clone(), walk(v, depth + 1)))
                    .collect::<Map<_, _>>(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(|v| walk(v, depth + 1)).collect()),
            Value::String(s) => Value::String(secrets::redact_string(s)),
            other => other.clone(),
        }
    }
    walk(value, 0)
}

/// Project the pacing fields of a daemon status. Missing fields are `null`, never 0.
pub fn pacing_view(status: &Value) -> Value {
    Value::Object(
        PACING_FIELDS
            .iter()
            .map(|&k| (k.to_owned(), status.get(k).cloned().unwrap_or(Value::Null)))
            .collect(),
    )
}

/// Parse `/v1/ready`'s query: absent or empty, or exactly one
/// `max_snapshot_age=<seconds>` with a finite value greater than 0. Anything else is
/// an error code; the presented value is never echoed.
pub fn ready_max_age(query: Option<&str>) -> Result<f64, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(READY_DEFAULT_MAX_AGE_S);
    }
    let mut max_age = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if name != READY_MAX_AGE_PARAM {
            return Err("unknown_query_parameter");
        }
        let seconds = value
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("invalid_max_snapshot_age")?;
        if max_age.replace(seconds).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    max_age.ok_or("invalid_query")
}

/// Strict readiness from the status snapshot alone, matching
/// `usage_watch.py status --check-ready`: it needs a zoned RFC 3339 `snapshot_at`
/// that is at most `max_age_s` old and at most [`READY_FUTURE_TOLERANCE_S`] ahead.
/// `updated_at` is never used, so a live heartbeat over a stale snapshot is not ready.
/// Returns `(ready, ready_reason, snapshot_age_s)`; every doubt fails closed.
pub fn readiness(
    status: &Value,
    now: DateTime<Utc>,
    max_age_s: f64,
) -> (bool, &'static str, Option<f64>) {
    let Some(status) = status.as_object() else {
        return (false, "status_missing_or_unreadable", None);
    };
    let Some(raw) = status.get("snapshot_at").and_then(Value::as_str) else {
        return (false, "snapshot_at_missing", None);
    };
    // RFC 3339 requires an offset, so a naive timestamp is invalid, never assumed UTC.
    let Ok(stamp) = DateTime::parse_from_rfc3339(raw.trim()) else {
        return (false, "snapshot_at_invalid", None);
    };
    let age = now.signed_duration_since(stamp).num_milliseconds() as f64 / MILLIS_PER_SECOND;
    if age < -READY_FUTURE_TOLERANCE_S {
        (false, "snapshot_at_in_future", Some(age))
    } else if age > max_age_s {
        (false, "snapshot_stale", Some(age))
    } else {
        (true, "ok", Some(age))
    }
}
