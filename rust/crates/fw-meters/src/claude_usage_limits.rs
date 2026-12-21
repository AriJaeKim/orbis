// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.).
//! Claude Agent SDK usage replies and streaming rate-limit events.

#![forbid(unsafe_code)]

use serde_json::Value;

use crate::MeterError;
use crate::meter::{FIVE_HOUR, FULL_PERCENT, WEEKLY, document, iso_time, valid_epoch};

const SESSION_ID: &str = "five_hour";
const WEEKLY_ID: &str = "seven_day";
const MODEL_PREFIX: &str = "seven_day_";
const OVERAGE_EVENT: &str = "seven_day_overage_included";

#[derive(Clone, Debug, PartialEq)]
pub struct Allowance {
    pub id: String,
    pub label: String,
    pub duration_minutes: u32,
    pub usage_percent: Option<f64>,
    /// Unix seconds, if the provider supplied a valid reset.
    pub reset_at: Option<f64>,
    pub idle: bool,
    model_scope: Option<String>,
}

impl Allowance {
    /// Whether this allowance applies. Callers should also check utilization and reset.
    pub fn applies_to(&self, model: Option<&str>) -> bool {
        let Some(scope) = &self.model_scope else {
            return true;
        };
        model.is_some_and(|model| {
            let model = scope_token(model);
            model.match_indices(scope).any(|(start, _)| {
                let end = start + scope.len();
                (start == 0 || model.as_bytes()[start - 1] == b'_')
                    && (end == model.len() || model.as_bytes()[end] == b'_')
            })
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageLimits {
    pub allowances: Vec<Allowance>,
    pub monthly_spend_percent: Option<f64>,
    pub zero_spend_cap: bool,
    overage_model: Option<String>,
}

impl UsageLimits {
    /// Resolve an event into the same allowance ID used by the usage reply.
    /// A stream event carries a fraction and a Unix-second reset.
    pub fn rate_limit_update(&self, json: &[u8]) -> Result<Option<Allowance>, MeterError> {
        let event: Value = document(json)?;
        let Some(fraction) = event["utilization"].as_f64().filter(|n| n.is_finite()) else {
            return Ok(None);
        };
        let percent = percent(fraction.clamp(0.0, 1.0) * FULL_PERCENT);
        let reset = event["resetsAt"].as_f64().filter(|n| valid_epoch(*n));
        Ok(match event["rateLimitType"].as_str() {
            Some(SESSION_ID) => Some(session(percent, reset)),
            Some(WEEKLY_ID) => Some(weekly(percent, reset)),
            Some(OVERAGE_EVENT) => self
                .overage_model
                .as_deref()
                .and_then(|model| scoped(model, percent, reset)),
            _ => None,
        })
    }
}

/// Window name and measured (percent, Unix seconds), or an idle session.
pub type ProbeWindow = (&'static str, Option<(f64, i64)>);

/// The daemon persists both global windows atomically. Unlike the display
/// parser, reject missing, implausible or clamped readings before saving.
pub fn probe_windows(body: &Value, now: f64) -> Result<[ProbeWindow; 2], &'static str> {
    if !valid_epoch(now) {
        return Err("invalid clock epoch");
    }
    let data = body["rate_limits"]
        .as_object()
        .ok_or("missing Claude rate limits")?;
    let mut windows = [(SESSION_ID, None), (WEEKLY_ID, None)];
    for ((key, slot), minutes) in windows.iter_mut().zip([FIVE_HOUR, WEEKLY]) {
        let span = f64::from(minutes) * 60.0;
        let window = data.get(*key).ok_or("missing Claude usage window")?;
        let pct = window.get("utilization");
        let reset = window.get("resets_at");
        if *key == SESSION_ID
            && (window.is_null()
                || (reset.is_some_and(Value::is_null)
                    && pct.is_some_and(|p| p.is_null() || p.as_f64() == Some(0.0))))
        {
            continue;
        }
        let pct = pct
            .and_then(Value::as_f64)
            .filter(|n| (0.0..=FULL_PERCENT).contains(n))
            .ok_or("invalid Claude utilization")?;
        let reset = reset
            .and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s.trim()).ok())
            .filter(|t| {
                let reset_secs = t.timestamp_millis() as f64 / 1000.0;
                valid_epoch(reset_secs) && (now - 3600.0..=now + span + 3600.0).contains(&reset_secs)
            })
            .ok_or("invalid Claude reset timestamp")?;
        *slot = Some((pct + 0.0, reset.timestamp()));
    }
    Ok(windows)
}

/// Parse the SDK get_usage reply. An unsupported reply is unavailable. A
/// supported reply can carry idle or unknown readings, including spend-only plans.
pub fn parse_usage_response(json: &[u8]) -> Result<UsageLimits, MeterError> {
    let payload: Value = document(json)?;
    match payload["rate_limits_available"].as_bool() {
        Some(true) => {}
        Some(false) => return Err(MeterError::Unavailable),
        None => return Err(MeterError::InvalidData),
    }
    let limits = &payload["rate_limits"];
    if !limits.is_object() {
        return Err(MeterError::InvalidData);
    }
    let mut result = UsageLimits {
        monthly_spend_percent: spend_percent(limits),
        zero_spend_cap: limits["extra_usage"]["is_enabled"].as_bool() == Some(true)
            && limits["extra_usage"]["monthly_limit"].as_f64() == Some(0.0),
        ..UsageLimits::default()
    };
    for id in [SESSION_ID, WEEKLY_ID] {
        let window = &limits[id];
        if !window.is_object() {
            continue;
        }
        let usage = window["utilization"].as_f64().and_then(percent);
        let reset = window["resets_at"].as_str().and_then(iso_time);
        result.allowances.push(if id == SESSION_ID {
            session(usage, reset)
        } else {
            weekly(usage, reset)
        });
    }
    if let Some(entries) = limits["model_scoped"].as_array() {
        for entry in entries {
            let Some(model) = entry["display_name"].as_str().map(str::trim) else {
                continue;
            };
            let usage = entry["utilization"].as_f64().and_then(percent);
            let reset = entry["resets_at"].as_str().and_then(iso_time);
            if let Some(window) = scoped(model, usage, reset) {
                if usage.is_some() && result.overage_model.is_none() {
                    result.overage_model = Some(model.to_owned());
                }
                result.allowances.push(window);
            }
        }
    }
    result.allowances.sort_by(|a, b| {
        a.duration_minutes
            .cmp(&b.duration_minutes)
            .then(a.id.cmp(&b.id))
    });
    Ok(result)
}

fn session(usage: Option<f64>, reset_at: Option<f64>) -> Allowance {
    let idle = usage == Some(0.0) && reset_at.is_none();
    Allowance {
        id: SESSION_ID.into(),
        label: "Session".into(),
        duration_minutes: FIVE_HOUR,
        usage_percent: usage.filter(|_| !idle),
        reset_at,
        idle,
        model_scope: None,
    }
}

fn weekly(usage_percent: Option<f64>, reset_at: Option<f64>) -> Allowance {
    Allowance {
        id: WEEKLY_ID.into(),
        label: "Weekly".into(),
        duration_minutes: WEEKLY,
        usage_percent,
        reset_at,
        idle: false,
        model_scope: None,
    }
}

fn scoped(model: &str, usage_percent: Option<f64>, reset_at: Option<f64>) -> Option<Allowance> {
    let scope = scope_token(model);
    if scope.is_empty() {
        return None;
    }
    Some(Allowance {
        id: format!("{MODEL_PREFIX}{scope}"),
        label: format!("Weekly · {model}"),
        model_scope: Some(scope),
        ..weekly(usage_percent, reset_at)
    })
}

fn scope_token(model: &str) -> String {
    model
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_")
        .to_ascii_lowercase()
}

fn percent(value: f64) -> Option<f64> {
    value.is_finite().then(|| value.clamp(0.0, FULL_PERCENT))
}

fn amount_percent(used: f64, limit: f64) -> Option<f64> {
    if !used.is_finite() || !limit.is_finite() || used < 0.0 || limit <= 0.0 {
        return None;
    }
    percent((used / limit).min(1.0) * FULL_PERCENT)
}

fn precise_spend(spend: &Value) -> Option<f64> {
    if spend["enabled"].as_bool() != Some(true) {
        return None;
    }
    let used = &spend["used"];
    let limit = &spend["limit"];
    let currency = used["currency"].as_str()?.trim();
    if currency.is_empty()
        || currency != limit["currency"].as_str()?.trim()
        || used["exponent"].as_u64()? != limit["exponent"].as_u64()?
    {
        return None;
    }
    amount_percent(
        used["amount_minor"].as_u64()? as f64,
        limit["amount_minor"].as_u64()? as f64,
    )
}

fn spend_percent(limits: &Value) -> Option<f64> {
    if let Some(spend) = precise_spend(&limits["spend"]) {
        return Some(spend);
    }
    let extra = &limits["extra_usage"];
    if extra["is_enabled"].as_bool() != Some(true) {
        return None;
    }
    extra["used_credits"]
        .as_f64()
        .zip(extra["monthly_limit"].as_f64())
        .and_then(|(used, limit)| amount_percent(used, limit))
        .or_else(|| {
            extra["utilization"]
                .as_f64()
                .filter(|n| *n >= 0.0)
                .and_then(percent)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn probe_body(reset: &str) -> Value {
        json!({"rate_limits": {"five_hour": null,
            "seven_day": {"utilization": -0.0, "resets_at": reset}}})
    }

    #[test]
    fn probe_rejects_invalid_clock() {
        let body = probe_body("1970-01-01T00:00:02Z");
        for now in [0.0, -1.0, f64::NAN] {
            assert_eq!(probe_windows(&body, now), Err("invalid clock epoch"));
        }
    }

    #[test]
    fn probe_rejects_invalid_reset() {
        for reset in ["bad", "1969-12-31T23:59:59Z", "1970-01-01T00:00:00Z"] {
            assert_eq!(
                probe_windows(&probe_body(reset), 1.0),
                Err("invalid Claude reset timestamp")
            );
        }
    }

    #[test]
    fn probe_normalizes_negative_zero() {
        let body = probe_body("1970-01-01T00:00:02Z");
        let windows = probe_windows(&body, 1.0).unwrap();
        assert_eq!(windows[1].1.unwrap().0.to_bits(), 0.0_f64.to_bits());
    }

    #[test]
    fn reads_global_and_model_scoped_windows() {
        let usage = parse_usage_response(
            br#"{
            "rate_limits_available":true,
            "rate_limits":{
                "five_hour":{"utilization":54,"resets_at":"2026-07-18T14:39:00Z"},
                "seven_day":{"utilization":18.4,"resets_at":"2026-07-24T08:59:00+00:00"},
                "seven_day_opus":{"utilization":3},
                "model_scoped":[
                    {"display_name":"Fable","utilization":100,"resets_at":"2026-07-24T08:59:00Z"},
                    {"display_name":"Ghost","utilization":null},
                    {"display_name":"--","utilization":100}, null
                ]
            }
        }"#,
        )
        .unwrap();
        let [session, weekly, fable, ghost] = usage.allowances.as_slice() else {
            panic!("unexpected allowances: {:?}", usage.allowances);
        };
        assert_eq!(
            (
                &*session.id,
                session.duration_minutes,
                session.usage_percent
            ),
            ("five_hour", FIVE_HOUR, Some(54.0))
        );
        assert_eq!(session.reset_at, Some(1_784_385_540.0));
        assert_eq!(
            (&*weekly.id, weekly.duration_minutes, weekly.usage_percent),
            ("seven_day", WEEKLY, Some(18.4))
        );
        assert_eq!(weekly.reset_at, fable.reset_at);
        assert_eq!(fable.label, "Weekly · Fable");
        assert_eq!(fable.usage_percent, Some(FULL_PERCENT));
        assert_eq!(ghost.usage_percent, None);
        assert!(weekly.applies_to(None));
        assert!(fable.applies_to(Some("Claude-FABLE-5")));
        assert!(!fable.applies_to(Some("claude-opus-4")));
        assert!(!fable.applies_to(Some("claude-defable-5")));
        assert!(!fable.applies_to(None));

        let update = usage
            .rate_limit_update(
                br#"{
            "rateLimitType":"seven_day_overage_included","utilization":0.73,"resetsAt":1784000000
        }"#,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            (update.id, update.usage_percent, update.reset_at),
            (fable.id.clone(), Some(73.0), Some(1_784_000_000.0))
        );
    }

    #[test]
    fn distinguishes_idle_unknown_and_measured_zero() {
        for (window, expected_usage, idle) in [
            (json!({"utilization":0,"resets_at":null}), None, true),
            (json!({"utilization":null}), None, false),
            (json!({"utilization":"0"}), None, false),
            (
                json!({"utilization":0,"resets_at":"2026-07-18T14:39:00Z"}),
                Some(0.0),
                false,
            ),
            (
                json!({"utilization":12,"resets_at":"invalid"}),
                Some(12.0),
                false,
            ),
        ] {
            let input = json!({"rate_limits_available":true,"rate_limits":{"five_hour":window}});
            let limits = parse_usage_response(input.to_string().as_bytes()).unwrap();
            let session = &limits.allowances[0];
            assert_eq!(
                (session.usage_percent, session.idle),
                (expected_usage, idle)
            );
        }
        assert_eq!(
            parse_usage_response(br#"{"rate_limits_available":false}"#),
            Err(MeterError::Unavailable)
        );
        assert_eq!(
            parse_usage_response(br#"{"rate_limits_available":true,"rate_limits":null}"#),
            Err(MeterError::InvalidData)
        );
    }

    #[test]
    fn prefers_precise_enterprise_spend_and_falls_back_to_extra_usage() {
        let mut input = json!({"rate_limits_available":true,"rate_limits":{
            "five_hour":null, "seven_day":null,
            "spend":{
                "enabled":true,
                "used":{"amount_minor":4631,"currency":"USD","exponent":2},
                "limit":{"amount_minor":50000,"currency":" USD ","exponent":2},
                "percent":9
            },
            "extra_usage":{"is_enabled":true,"used_credits":30000,"monthly_limit":50000,"utilization":61}
        }});
        let read = |input: &Value| parse_usage_response(input.to_string().as_bytes()).unwrap();
        let spend_only = read(&input);
        assert!(spend_only.allowances.is_empty());
        assert!((spend_only.monthly_spend_percent.unwrap() - 9.262).abs() < 1e-12);

        input["rate_limits"]["five_hour"] = json!({"utilization":12});
        let rolling = read(&input);
        assert_eq!(rolling.allowances[0].usage_percent, Some(12.0));
        assert_eq!(
            rolling.monthly_spend_percent,
            spend_only.monthly_spend_percent
        );

        input["rate_limits"]["spend"]["limit"]["exponent"] = json!(3);
        assert_eq!(read(&input).monthly_spend_percent, Some(60.0));
        input["rate_limits"]["spend"]["limit"]["exponent"] = json!(2);
        input["rate_limits"]["spend"]["limit"]["currency"] = json!("EUR");
        assert_eq!(read(&input).monthly_spend_percent, Some(60.0));
        input["rate_limits"]["extra_usage"]["used_credits"] = Value::Null;
        assert_eq!(read(&input).monthly_spend_percent, Some(61.0));
        input["rate_limits"]["extra_usage"]["monthly_limit"] = json!(0);
        input["rate_limits"]["extra_usage"]["utilization"] = Value::Null;
        let without_spend = read(&input);
        assert!(without_spend.zero_spend_cap);
        assert_eq!(without_spend.monthly_spend_percent, None);
        input["rate_limits"]["extra_usage"]["is_enabled"] = json!(false);
        assert!(!read(&input).zero_spend_cap);
    }

    #[test]
    fn streams_weekly_fraction_and_omits_unmapped_events() {
        let limits = UsageLimits::default();
        let update = limits
            .rate_limit_update(
                br#"{
            "rateLimitType":"seven_day","utilization":0.85,"resetsAt":1784000000
        }"#,
            )
            .unwrap()
            .unwrap();
        assert_eq!(update, weekly(Some(85.0), Some(1_784_000_000.0)));
        for input in [
            br#"{"rateLimitType":"seven_day_overage_included","utilization":1}"#.as_slice(),
            br#"{"rateLimitType":"seven_day","utilization":null}"#.as_slice(),
            br#"{"rateLimitType":"seven_day_opus","utilization":1}"#.as_slice(),
        ] {
            assert_eq!(limits.rate_limit_update(input).unwrap(), None);
        }
        let idle = limits
            .rate_limit_update(br#"{"rateLimitType":"five_hour","utilization":0,"resetsAt":0}"#)
            .unwrap()
            .unwrap();
        assert!(idle.idle);
        assert_eq!(idle.usage_percent, None);
    }
}
