//! T3 Code HTTP quota-source projection (`GET /v1/integrations/t3/quota-source`).
//!
//! Projects live `claude`, `codex`, and `gemini` meter windows from `fw-daemon`'s
//! status snapshot into T3's `version: 1` HTTP quota-source contract
//! (`https://t3.codes/docs/usage`).
//!
//! Fail-closed integrity invariant: unknown, stale, demo, expired, or non-finite
//! readings are always omitted — never coerced to `0%`. Genuine live `0%` readings
//! with a valid future reset timestamp are preserved.
#![forbid(unsafe_code)]

use crate::{
    http::{READY_DEFAULT_MAX_AGE_S, READY_FUTURE_TOLERANCE_S},
    storage::{invalid, read, verify_dir_no_reparse},
};
use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use fw_core::secrets;
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, io, path::Path};

/// T3 HTTP quota-source payload version.
pub const T3_QUOTA_VERSION: u8 = 1;
/// Top-level `config.json` key for overriding provider instance IDs.
pub const T3_PROVIDER_INSTANCE_IDS_KEY: &str = "t3_provider_instance_ids";
/// Default T3 `providerInstanceId` for Claude.
pub const DEFAULT_CLAUDE_PROVIDER_INSTANCE_ID: &str = "claudeAgent";
/// Default T3 `providerInstanceId` for Codex.
pub const DEFAULT_CODEX_PROVIDER_INSTANCE_ID: &str = "codex";
/// Default T3 `providerInstanceId` for Gemini / Antigravity.
pub const DEFAULT_GEMINI_PROVIDER_INSTANCE_ID: &str = "antigravity";

const CONFIG_FILE: &str = "config.json";
const PROVIDERS: [&str; 3] = ["claude", "codex", "gemini"];
const MAX_PROVIDER_INSTANCE_ID_LEN: usize = 128;
const DEFAULT_INTERVAL_S: f64 = 30.0;
const MAX_INTERVAL_S: f64 = 300.0;
/// Maximum observation age for `claude` statusline and `gemini` CLI meters (30 min).
const SLOW_METER_MAX_AGE_S: f64 = 1800.0;
/// Upper RFC 3339 timestamp bound (`9999-12-31T23:59:59Z`).
const MAX_EPOCH_SECS: f64 = 253_402_300_799.0;
const MILLIS_PER_SECOND: f64 = 1000.0;
const FIVE_HOUR_MIN: u64 = 300;
const WEEKLY_MIN: u64 = 10_080;
const MONTHLY_MIN_LO: u64 = 40_320; // 28 days
const MONTHLY_MIN_HI: u64 = 44_640; // 31 days

/// Mapping from Fleet Watch provider names (`claude`, `codex`, `gemini`) to T3
/// `providerInstanceId` values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct T3QuotaConfig {
    pub provider_instance_ids: BTreeMap<String, String>,
}

impl Default for T3QuotaConfig {
    fn default() -> Self {
        let mut provider_instance_ids = BTreeMap::new();
        provider_instance_ids.insert(
            "claude".to_owned(),
            DEFAULT_CLAUDE_PROVIDER_INSTANCE_ID.to_owned(),
        );
        provider_instance_ids.insert(
            "codex".to_owned(),
            DEFAULT_CODEX_PROVIDER_INSTANCE_ID.to_owned(),
        );
        provider_instance_ids.insert(
            "gemini".to_owned(),
            DEFAULT_GEMINI_PROVIDER_INSTANCE_ID.to_owned(),
        );
        Self {
            provider_instance_ids,
        }
    }
}

impl T3QuotaConfig {
    /// Missing keys select defaults. Explicit empty IDs disable cache lookup.
    pub(crate) fn disabled() -> Self {
        let mut config = Self::default();
        config.provider_instance_ids.values_mut().for_each(String::clear);
        config.provider_instance_ids.insert(fw_core::providers::CODEX_API.into(), String::new());
        config
    }

    /// Parse optional `t3_provider_instance_ids` (top-level, under `daemon_http`, or
    /// `t3_quota_source.provider_instances`) from a parsed `config.json`. Invalid
    /// shapes or values fail closed with an error.
    pub fn from_config(config: &Value) -> io::Result<Self> {
        let mut out = Self::default();
        let sources = [
            config
                .get("t3_quota_source")
                .and_then(|section| section.get("provider_instances")),
            config
                .get("daemon_http")
                .and_then(|section| section.get(T3_PROVIDER_INSTANCE_IDS_KEY)),
            config.get(T3_PROVIDER_INSTANCE_IDS_KEY),
        ];
        for source in sources.into_iter().flatten() {
            if source.is_null() {
                continue;
            }
            apply_provider_instance_ids(&mut out.provider_instance_ids, source)?;
        }
        Ok(out)
    }

    /// Load from `<skill_dir>/config.json`. A missing or unreadable file falls back to
    /// the built-in defaults; a readable file with malformed `t3_provider_instance_ids`
    /// fails closed.
    pub fn load(skill_dir: &Path) -> io::Result<Self> {
        let limits = fw_core::json::Limits::default();
        let parsed = verify_dir_no_reparse(skill_dir)
            .and_then(|()| read(&skill_dir.join(CONFIG_FILE), limits.max_bytes))
            .ok()
            .and_then(|b| fw_core::json::parse_strict(&b, limits).ok());
        match parsed {
            Some(config) => Self::from_config(&config),
            None => Ok(Self::default()),
        }
    }

    // A subscription instance must never opt a prompt into API billing.
    pub(crate) fn codex_api_instance_id(&self) -> Option<&str> {
        let id = self.provider_instance_id(fw_core::providers::CODEX_API);
        let reserved = ["auto", "codex", "claude", "gemini", "antigravity", "bonsai", "ollama"];
        if reserved.iter().any(|name| name.eq_ignore_ascii_case(id))
            || PROVIDERS.iter().any(|p| self.provider_instance_id(p).eq_ignore_ascii_case(id))
        {
            return None;
        }
        Some(id)
    }

    pub(crate) fn codex_api_id<'a>(&self, id: &'a str) -> Option<&'a str> {
        fw_core::providers::codex_api_id(id).or_else(|| {
            self.codex_api_instance_id()
                .filter(|instance| instance.eq_ignore_ascii_case(id))
                .map(|_| fw_core::providers::CODEX_API)
        })
    }

    /// Return the configured T3 `providerInstanceId` for a provider, falling back to
    /// the built-in default if not present in the map.
    pub fn provider_instance_id<'a>(&'a self, provider: &str) -> &'a str {
        if let Some(id) = self.provider_instance_ids.get(provider) {
            return id.as_str();
        }
        match provider {
            "claude" => DEFAULT_CLAUDE_PROVIDER_INSTANCE_ID,
            "codex" => DEFAULT_CODEX_PROVIDER_INSTANCE_ID,
            fw_core::providers::CODEX_API => fw_core::providers::CODEX_API_T3,
            "gemini" => DEFAULT_GEMINI_PROVIDER_INSTANCE_ID,
            _ => "",
        }
    }
}

fn apply_provider_instance_ids(
    target: &mut BTreeMap<String, String>,
    value: &Value,
) -> io::Result<()> {
    let Some(map) = value.as_object() else {
        return Err(invalid("t3_provider_instance_ids must be a JSON object"));
    };
    for (raw_key, raw_val) in map {
        let key = raw_key.trim().to_ascii_lowercase();
        if key != fw_core::providers::CODEX_API && !PROVIDERS.contains(&key.as_str()) {
            return Err(invalid(
                "t3_provider_instance_ids keys must be one of claude, codex, codex_api, gemini",
            ));
        }
        let Some(val) = raw_val.as_str() else {
            return Err(invalid(
                "t3_provider_instance_ids values must be non-empty strings",
            ));
        };
        let trimmed = val.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_PROVIDER_INSTANCE_ID_LEN
            || trimmed.chars().any(char::is_control)
            || secrets::looks_like_raw_secret(trimmed, false)
        {
            return Err(invalid(
                "t3_provider_instance_ids values must be safe non-empty identifiers",
            ));
        }
        target.insert(key, trimmed.to_owned());
    }
    Ok(())
}

fn provider_label(provider: &str) -> &'static str {
    match provider {
        "claude" => "Claude",
        "codex" => "Codex",
        "gemini" => "Gemini",
        _ => "Unknown",
    }
}

/// Round to `places` decimal places and normalize `-0.0` to `0.0`.
fn round_to(x: f64, places: usize) -> f64 {
    let rounded: f64 = format!("{x:.places$}").parse().unwrap_or(x);
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn utc_from_epoch_secs(raw: f64) -> Option<DateTime<Utc>> {
    if !raw.is_finite() {
        return None;
    }
    let secs = if raw.abs() > 1e11 { raw / 1000.0 } else { raw };
    if !secs.is_finite() || secs <= 0.0 || secs > MAX_EPOCH_SECS {
        return None;
    }
    let whole = secs.floor() as i64;
    let nanos = ((secs - secs.floor()) * 1e9).round() as u32;
    let (whole, nanos) = if nanos >= 1_000_000_000 {
        (whole.checked_add(1)?, nanos - 1_000_000_000)
    } else {
        (whole, nanos)
    };
    Utc.timestamp_opt(whole, nanos).single()
}

/// Parse a timestamp strictly as UTC: either a finite JSON epoch number (seconds or
/// milliseconds) or a zoned RFC 3339 string. Naive strings, booleans, and nulls fail.
fn parse_timestamp_utc(value: &Value) -> Option<DateTime<Utc>> {
    match value {
        Value::Number(n) => utc_from_epoch_secs(n.as_f64()?),
        Value::String(s) => DateTime::parse_from_rfc3339(s.trim())
            .ok()
            .map(|dt| dt.with_timezone(&Utc)),
        _ => None,
    }
}

fn age_seconds(now: DateTime<Utc>, stamp: DateTime<Utc>) -> f64 {
    now.signed_duration_since(stamp).num_milliseconds() as f64 / MILLIS_PER_SECOND
}

fn is_fresh_stamp(now: DateTime<Utc>, stamp: DateTime<Utc>, max_age_s: f64) -> bool {
    let age = age_seconds(now, stamp);
    age.is_finite() && age >= -READY_FUTURE_TOLERANCE_S && age <= max_age_s
}

fn status_interval_s(status: &Map<String, Value>) -> f64 {
    status
        .get("interval_s")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.min(MAX_INTERVAL_S))
        .unwrap_or(DEFAULT_INTERVAL_S)
}

fn entry_is_fresh(
    provider: &str,
    entry: &Map<String, Value>,
    interval_s: f64,
    now: DateTime<Utc>,
    max_age_override: Option<f64>,
) -> bool {
    // Reject demo or synthetic readings unconditionally.
    if entry.get("demo") == Some(&Value::Bool(true))
        || entry
            .get("source")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("demo"))
    {
        return false;
    }

    // Reject explicit errors.
    if entry.get("error").is_some_and(|v| !v.is_null()) {
        return false;
    }

    // Strict live/ok/stale checks: if a flag is present it must be the exact JSON
    // boolean indicating live, healthy, non-stale data, and at least one of `live`
    // or `ok` must be explicitly `true`.
    let live_true = match entry.get("live") {
        Some(Value::Bool(true)) => true,
        Some(_) => return false,
        None => false,
    };
    let ok_true = match entry.get("ok") {
        Some(Value::Bool(true)) => true,
        Some(_) => return false,
        None => false,
    };
    if !(live_true || ok_true) {
        return false;
    }
    if let Some(stale) = entry.get("stale")
        && stale != &Value::Bool(false)
    {
        return false;
    }

    let is_gemini_cli = provider == "gemini"
        && entry.get("source").and_then(Value::as_str) != Some("language_server");
    let default_checked_max = if is_gemini_cli {
        SLOW_METER_MAX_AGE_S.max(3.0 * interval_s)
    } else {
        READY_DEFAULT_MAX_AGE_S.max(3.0 * interval_s)
    };
    let default_as_of_max = if provider == "claude" || is_gemini_cli {
        SLOW_METER_MAX_AGE_S.max(3.0 * interval_s)
    } else {
        READY_DEFAULT_MAX_AGE_S.max(3.0 * interval_s)
    };
    let checked_max = max_age_override.unwrap_or(default_checked_max);
    let as_of_max = max_age_override.unwrap_or(default_as_of_max);

    let checked_at = match entry.get("checked_at") {
        Some(v) => {
            let Some(ts) = parse_timestamp_utc(v) else {
                return false;
            };
            if !is_fresh_stamp(now, ts, checked_max) {
                return false;
            }
            Some(ts)
        }
        None => None,
    };
    let as_of = match entry.get("as_of") {
        Some(v) => {
            let Some(ts) = parse_timestamp_utc(v) else {
                return false;
            };
            if !is_fresh_stamp(now, ts, as_of_max) {
                return false;
            }
            Some(ts)
        }
        None => None,
    };

    // Require at least one valid fresh timestamp on the meter entry so undated data
    // can never masquerade as fresh.
    if checked_at.is_none() && as_of.is_none() {
        return false;
    }
    if let (Some(seen), Some(checked)) = (as_of, checked_at)
        && age_seconds(checked, seen) < -READY_FUTURE_TOLERANCE_S
    {
        return false;
    }
    true
}

fn kind_and_label_for_minutes(
    minutes: Option<u64>,
    default_kind: &'static str,
    default_label: &str,
) -> (&'static str, String) {
    match minutes {
        Some(FIVE_HOUR_MIN) => ("session", "5-hour window".to_owned()),
        Some(WEEKLY_MIN) => ("weekly", "7-day window".to_owned()),
        Some(m) if (MONTHLY_MIN_LO..=MONTHLY_MIN_HI).contains(&m) => {
            ("monthly", "Monthly window".to_owned())
        }
        Some(m) if m > 0 => ("other", format!("{m}m window")),
        _ => (default_kind, default_label.to_owned()),
    }
}

fn extract_used_percent(win: &Map<String, Value>) -> Option<f64> {
    let raw = ["pct", "used_pct", "usedPercent", "used_percentage"]
        .into_iter()
        .find_map(|key| win.get(key))?;
    let pct = raw.as_f64()?;
    if !pct.is_finite() || !(0.0..=100.0).contains(&pct) {
        return None;
    }
    let rounded = round_to(pct, 2);
    (rounded.is_finite() && (0.0..=100.0).contains(&rounded)).then_some(rounded)
}

fn extract_reset_utc(win: &Map<String, Value>) -> Option<DateTime<Utc>> {
    let raw = ["resets_at_epoch", "resets_at", "resetsAt"]
        .into_iter()
        .find_map(|key| win.get(key).filter(|v| !v.is_null()))?;
    parse_timestamp_utc(raw)
}

fn build_window(
    win_val: &Value,
    id: &str,
    default_kind: &'static str,
    default_label: &str,
    now: DateTime<Utc>,
) -> Option<Value> {
    let win = win_val.as_object()?;
    if win.get("stale") == Some(&Value::Bool(true))
        || win.get("demo") == Some(&Value::Bool(true))
        || matches!(win.get("live"), Some(v) if v != &Value::Bool(true))
    {
        return None;
    }
    // Fail closed on reset_passed (including non-boolean truthy strings like "true").
    match win.get("reset_passed") {
        None | Some(Value::Bool(false)) => {}
        _ => return None,
    }
    let used_pct = extract_used_percent(win)?;
    let reset_dt = extract_reset_utc(win)?;
    // Expired windows (already reset at or before `now`) are omitted, never zeroed.
    if reset_dt <= now {
        return None;
    }
    let window_min = win.get("window_min").and_then(Value::as_u64);
    let (kind, label) = kind_and_label_for_minutes(window_min, default_kind, default_label);
    let resets_at = reset_dt.to_rfc3339_opts(SecondsFormat::Secs, true);
    Some(json!({
        "id": id,
        "kind": kind,
        "label": label,
        "usedPercent": used_pct,
        "resetsAt": resets_at,
    }))
}

fn claude_windows(entry: &Map<String, Value>, now: DateTime<Utc>) -> Vec<Value> {
    let mut windows = Vec::new();
    for (key, kind, label) in [
        ("five_hour", "session", "5-hour window"),
        ("seven_day", "weekly", "7-day window"),
        ("monthly", "monthly", "Monthly window"),
    ] {
        if let Some(raw) = entry.get(key)
            && let Some(window) = build_window(raw, key, kind, label, now)
        {
            windows.push(window);
        }
    }
    windows
}

fn codex_windows(entry: &Map<String, Value>, now: DateTime<Utc>) -> Vec<Value> {
    let mut windows = Vec::new();
    let has_five_hour_alias = entry.get("five_hour").is_some_and(Value::is_object);
    let weekly_key = if entry.get("weekly").is_some_and(Value::is_object) {
        Some("weekly")
    } else if entry.get("seven_day").is_some_and(Value::is_object) {
        Some("seven_day")
    } else {
        None
    };

    if let Some(raw) = entry.get("five_hour")
        && let Some(window) = build_window(raw, "five_hour", "session", "5-hour window", now)
    {
        windows.push(window);
    }
    if let Some(wkey) = weekly_key
        && let Some(raw) = entry.get(wkey)
        && let Some(window) = build_window(raw, "weekly", "weekly", "7-day window", now)
    {
        windows.push(window);
    }

    // Include `primary` / `secondary` slots that were not already represented via the
    // canonical `five_hour` / `weekly` aliases so Codex windows are never duplicated.
    for (slot, fallback_label) in [
        ("primary", "Primary window"),
        ("secondary", "Secondary window"),
    ] {
        let Some(raw) = entry.get(slot).filter(|v| v.is_object()) else {
            continue;
        };
        let window_min = raw.get("window_min").and_then(Value::as_u64);
        if window_min == Some(FIVE_HOUR_MIN) && has_five_hour_alias {
            continue;
        }
        if window_min == Some(WEEKLY_MIN) && weekly_key.is_some() {
            continue;
        }
        let (id, default_kind, default_label) = match window_min {
            Some(FIVE_HOUR_MIN) => ("five_hour", "session", "5-hour window"),
            Some(WEEKLY_MIN) => ("weekly", "weekly", "7-day window"),
            _ => (slot, "other", fallback_label),
        };
        if let Some(window) = build_window(raw, id, default_kind, default_label, now) {
            windows.push(window);
        }
    }
    windows
}

fn gemini_windows(entry: &Map<String, Value>, now: DateTime<Utc>) -> Vec<Value> {
    let mut windows = Vec::new();
    let has_slots = entry.get("primary").is_some_and(Value::is_object)
        || entry.get("secondary").is_some_and(Value::is_object);
    if has_slots {
        for (slot, default_kind, default_label) in [
            ("primary", "session", "5-hour window"),
            ("secondary", "weekly", "7-day window"),
        ] {
            if let Some(raw) = entry.get(slot)
                && let Some(window) = build_window(raw, slot, default_kind, default_label, now)
            {
                windows.push(window);
            }
        }
    } else {
        for (key, kind, label) in [
            ("five_hour", "session", "5-hour window"),
            ("seven_day", "weekly", "7-day window"),
            ("weekly", "weekly", "7-day window"),
        ] {
            if let Some(raw) = entry.get(key)
                && let Some(window) = build_window(raw, key, kind, label, now)
            {
                windows.push(window);
            }
        }
    }
    windows
}

/// Project a daemon status snapshot into the T3 Code HTTP quota-source `version: 1`
/// JSON document at wall-clock time `now`.
pub fn project_quota(
    status: &Value,
    config: &T3QuotaConfig,
    now: DateTime<Utc>,
    max_age_override: Option<f64>,
) -> Value {
    let empty = || json!({"version": T3_QUOTA_VERSION, "accounts": []});
    let Some(status_obj) = status.as_object() else {
        return empty();
    };
    if status_obj.get("demo") == Some(&Value::Bool(true))
        || status_obj
            .get("source")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("demo"))
    {
        return empty();
    }

    let interval_s = status_interval_s(status_obj);
    let container_max_age =
        max_age_override.unwrap_or_else(|| READY_DEFAULT_MAX_AGE_S.max(3.0 * interval_s));
    if let Some(updated_raw) = status_obj.get("updated_at").filter(|v| !v.is_null()) {
        let Some(updated_dt) = parse_timestamp_utc(updated_raw) else {
            return empty();
        };
        if !is_fresh_stamp(now, updated_dt, container_max_age) {
            return empty();
        }
    }

    let Some(meters_obj) = status_obj.get("meters").and_then(Value::as_object) else {
        return empty();
    };

    let mut accounts = Vec::new();
    for provider in PROVIDERS {
        let Some(entry) = meters_obj.get(provider).and_then(Value::as_object) else {
            continue;
        };
        if !entry_is_fresh(provider, entry, interval_s, now, max_age_override) {
            continue;
        }
        let windows = match provider {
            "claude" => claude_windows(entry, now),
            "codex" => codex_windows(entry, now),
            "gemini" => gemini_windows(entry, now),
            _ => Vec::new(),
        };
        if windows.is_empty() {
            continue;
        }
        let mut account = Map::new();
        account.insert("id".to_owned(), json!(provider));
        account.insert("label".to_owned(), json!(provider_label(provider)));
        let instance_id = config.provider_instance_id(provider);
        if !instance_id.is_empty() {
            account.insert("providerInstanceId".to_owned(), json!(instance_id));
        }
        account.insert("windows".to_owned(), Value::Array(windows));
        accounts.push(Value::Object(account));
    }

    json!({
        "version": T3_QUOTA_VERSION,
        "accounts": accounts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;
    use std::fs;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    const NOW_ISO: &str = "2026-12-06T20:00:00Z";

    #[test]
    fn codex_api_alias_follows_the_configured_instance_only() {
        for (instance, old_alias) in [("codex_2", Some("codex_api")), ("api-Work", None)] {
            let cfg = T3QuotaConfig::from_config(&json!({
                "t3_provider_instance_ids": {"codex_api": instance}
            })).unwrap();
            assert_eq!(cfg.codex_api_id("codex_2"), old_alias);
            assert_eq!(cfg.codex_api_id(instance), Some("codex_api"));
            assert_eq!(cfg.codex_api_id("codex"), None);
        }
        let cfg = T3QuotaConfig::from_config(&json!({
            "t3_provider_instance_ids": {"codex": "codex_2"}
        })).unwrap();
        assert_eq!(cfg.codex_api_id("codex_2"), None);
    }

    #[test]
    fn config_defaults_and_overrides_fail_closed() {
        let cfg = T3QuotaConfig::default();
        assert_eq!(cfg.provider_instance_id("claude"), "claudeAgent");
        assert_eq!(cfg.provider_instance_id("codex"), "codex");
        assert_eq!(cfg.provider_instance_id("codex_api"), "codex_2");
        assert_eq!(cfg.provider_instance_id("gemini"), "antigravity");

        // Partial override keeps built-in defaults for untouched providers.
        let custom = T3QuotaConfig::from_config(&json!({
            "t3_provider_instance_ids": {
                "claude": "work-claude",
                "codex": "team-codex"
            }
        }))
        .unwrap();
        assert_eq!(custom.provider_instance_id("claude"), "work-claude");
        assert_eq!(custom.provider_instance_id("codex"), "team-codex");
        assert_eq!(custom.provider_instance_id("gemini"), "antigravity");

        // Supports nested t3_quota_source.provider_instances with top-level precedence.
        let layered = T3QuotaConfig::from_config(&json!({
            "t3_quota_source": {
                "provider_instances": {
                    "claude": "from-section",
                    "gemini": "from-section-gemini"
                }
            },
            "t3_provider_instance_ids": {
                "claude": "from-top-level"
            }
        }))
        .unwrap();
        assert_eq!(layered.provider_instance_id("claude"), "from-top-level");
        assert_eq!(
            layered.provider_instance_id("gemini"),
            "from-section-gemini"
        );

        // Invalid shapes or values fail closed.
        for bad in [
            json!({"t3_provider_instance_ids": []}),
            json!({"t3_provider_instance_ids": "claudeAgent"}),
            json!({"t3_provider_instance_ids": {"claude": ""}}),
            json!({"t3_provider_instance_ids": {"claude": "   "}}),
            json!({"t3_provider_instance_ids": {"claude": 123}}),
            json!({"t3_provider_instance_ids": {"claude": "bad\nid"}}),
            json!({"t3_provider_instance_ids": {"unknown": "foo"}}),
            json!({"t3_provider_instance_ids": {"claude": "a".repeat(MAX_PROVIDER_INSTANCE_ID_LEN + 1)}}),
            json!({"t3_provider_instance_ids": {"claude": concat!("sk", "-ant-abcdefghijklmnop")}}),
        ] {
            assert!(
                T3QuotaConfig::from_config(&bad).is_err(),
                "expected error for {bad}"
            );
        }

        // Load from skill dir: missing/malformed -> default; invalid key -> error.
        let skill = temp_root("fw-t3-quota-cfg");
        assert_eq!(
            T3QuotaConfig::load(&skill).unwrap(),
            T3QuotaConfig::default()
        );
        fs::write(skill.join(CONFIG_FILE), b"{not json").unwrap();
        assert_eq!(
            T3QuotaConfig::load(&skill).unwrap(),
            T3QuotaConfig::default()
        );
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"t3_provider_instance_ids":{"gemini":"custom-agy"}}"#,
        )
        .unwrap();
        assert_eq!(
            T3QuotaConfig::load(&skill)
                .unwrap()
                .provider_instance_id("gemini"),
            "custom-agy"
        );
        fs::write(
            skill.join(CONFIG_FILE),
            br#"{"t3_provider_instance_ids":{"gemini":""}}"#,
        )
        .unwrap();
        assert!(T3QuotaConfig::load(&skill).is_err());
        let _ = fs::remove_dir_all(&skill);
    }

    #[test]
    fn fresh_meters_project_all_three_providers_without_codex_duplicates() {
        let now = at(NOW_ISO);
        let reset_5h = at("2026-12-06T23:50:00Z").timestamp();
        let reset_7d = at("2026-12-11T22:00:00Z").timestamp();
        let status = json!({
            "updated_at": NOW_ISO,
            "interval_s": 30.0,
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "source": "statusline",
                    "as_of": "2026-12-06T11:58:00-08:00",
                    "checked_at": "2026-12-06T11:59:30-08:00",
                    "five_hour": {
                        "pct": 35.0,
                        "resets_at": "2026-12-06T15:50:00-08:00",
                        "resets_at_epoch": reset_5h
                    },
                    "seven_day": {
                        "pct": 62.25,
                        "resets_at": "2026-12-11T14:00:00-08:00",
                        "resets_at_epoch": reset_7d
                    }
                },
                "codex": {
                    "ok": true,
                    "stale": false,
                    "source": "app-server",
                    "as_of": "2026-12-06T19:59:00Z",
                    "checked_at": "2026-12-06T19:59:00Z",
                    "primary": {
                        "pct": 48.5,
                        "window_min": 10080,
                        "resets_at_epoch": reset_7d
                    },
                    "weekly": {
                        "pct": 48.5,
                        "window_min": 10080,
                        "resets_at_epoch": reset_7d
                    },
                    "secondary": {
                        "pct": 12.0,
                        "window_min": 300,
                        "resets_at_epoch": reset_5h
                    },
                    "five_hour": {
                        "pct": 12.0,
                        "window_min": 300,
                        "resets_at_epoch": reset_5h
                    }
                },
                "gemini": {
                    "ok": true,
                    "stale": false,
                    "source": "agy_cli",
                    "as_of": "2026-12-06T19:52:00Z",
                    "checked_at": "2026-12-06T19:52:00Z",
                    "primary": {
                        "pct": 0.0,
                        "window_min": 300,
                        "resets_at_epoch": reset_5h
                    },
                    "secondary": {
                        "pct": 19.75,
                        "window_min": 10080,
                        "resets_at_epoch": reset_7d
                    }
                }
            }
        });

        let out = project_quota(&status, &T3QuotaConfig::default(), now, None);
        assert_eq!(
            out,
            json!({
                "version": 1,
                "accounts": [
                    {
                        "id": "claude",
                        "label": "Claude",
                        "providerInstanceId": "claudeAgent",
                        "windows": [
                            {
                                "id": "five_hour",
                                "kind": "session",
                                "label": "5-hour window",
                                "usedPercent": 35.0,
                                "resetsAt": "2026-12-06T23:50:00Z"
                            },
                            {
                                "id": "seven_day",
                                "kind": "weekly",
                                "label": "7-day window",
                                "usedPercent": 62.25,
                                "resetsAt": "2026-12-11T22:00:00Z"
                            }
                        ]
                    },
                    {
                        "id": "codex",
                        "label": "Codex",
                        "providerInstanceId": "codex",
                        "windows": [
                            {
                                "id": "five_hour",
                                "kind": "session",
                                "label": "5-hour window",
                                "usedPercent": 12.0,
                                "resetsAt": "2026-12-06T23:50:00Z"
                            },
                            {
                                "id": "weekly",
                                "kind": "weekly",
                                "label": "7-day window",
                                "usedPercent": 48.5,
                                "resetsAt": "2026-12-11T22:00:00Z"
                            }
                        ]
                    },
                    {
                        "id": "gemini",
                        "label": "Gemini",
                        "providerInstanceId": "antigravity",
                        "windows": [
                            {
                                "id": "primary",
                                "kind": "session",
                                "label": "5-hour window",
                                "usedPercent": 0.0,
                                "resetsAt": "2026-12-06T23:50:00Z"
                            },
                            {
                                "id": "secondary",
                                "kind": "weekly",
                                "label": "7-day window",
                                "usedPercent": 19.75,
                                "resetsAt": "2026-12-11T22:00:00Z"
                            }
                        ]
                    }
                ]
            })
        );
    }

    #[test]
    fn codex_monthly_and_custom_window_durations_map_to_monthly_and_other() {
        let now = at(NOW_ISO);
        let reset = at("2027-01-01T00:00:00Z").timestamp();
        let status = json!({
            "updated_at": NOW_ISO,
            "meters": {
                "codex": {
                    "ok": true,
                    "stale": false,
                    "checked_at": NOW_ISO,
                    "primary": {
                        "pct": 25.0,
                        "window_min": 43200,
                        "resets_at_epoch": reset
                    },
                    "secondary": {
                        "pct": 10.0,
                        "window_min": 2880,
                        "resets_at_epoch": reset
                    }
                }
            }
        });
        let out = project_quota(&status, &T3QuotaConfig::default(), now, None);
        assert_eq!(
            out["accounts"][0]["windows"],
            json!([
                {
                    "id": "primary",
                    "kind": "monthly",
                    "label": "Monthly window",
                    "usedPercent": 25.0,
                    "resetsAt": "2027-01-01T00:00:00Z"
                },
                {
                    "id": "secondary",
                    "kind": "other",
                    "label": "2880m window",
                    "usedPercent": 10.0,
                    "resetsAt": "2027-01-01T00:00:00Z"
                }
            ])
        );
    }

    #[test]
    fn omits_stale_unknown_demo_expired_and_invalid_windows_never_coercing_to_zero() {
        let now = at(NOW_ISO);
        let future_reset = at("2026-12-06T23:50:00Z").timestamp();
        let past_reset = at("2026-12-06T19:59:59Z").timestamp();

        // Top-level demo snapshot -> empty accounts.
        let demo_status = json!({
            "demo": true,
            "updated_at": NOW_ISO,
            "meters": {
                "claude": {
                    "live": true,
                    "ok": true,
                    "stale": false,
                    "checked_at": NOW_ISO,
                    "five_hour": {"pct": 10.0, "resets_at_epoch": future_reset}
                }
            }
        });
        assert_eq!(
            project_quota(&demo_status, &T3QuotaConfig::default(), now, None),
            json!({"version": 1, "accounts": []})
        );

        // Stale heartbeat container -> empty accounts even if nested meter claims stale: false.
        let stale_container = json!({
            "updated_at": "2026-12-06T19:50:00Z",
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "checked_at": NOW_ISO,
                    "five_hour": {"pct": 10.0, "resets_at_epoch": future_reset}
                }
            }
        });
        assert_eq!(
            project_quota(&stale_container, &T3QuotaConfig::default(), now, None),
            json!({"version": 1, "accounts": []})
        );

        // Mixed per-provider & per-window invalid cases: only genuine live 0% survives.
        let mixed = json!({
            "updated_at": NOW_ISO,
            "meters": {
                "claude": {
                    "live": true,
                    "ok": true,
                    "stale": false,
                    "checked_at": NOW_ISO,
                    "as_of": NOW_ISO,
                    // Genuine live 0% with valid future reset -> MUST be included.
                    "five_hour": {"used_pct": 0.0, "resets_at": "2026-12-06T23:50:00Z"},
                    // Expired reset_passed -> MUST be omitted.
                    "seven_day": {"pct": 55.0, "resets_at_epoch": future_reset, "reset_passed": true}
                },
                "codex": {
                    "ok": true,
                    "stale": false,
                    "checked_at": NOW_ISO,
                    // Missing reset, out-of-range pct, null pct, past reset -> 0 valid windows -> account omitted.
                    "five_hour": {"pct": 101.0, "resets_at_epoch": future_reset},
                    "weekly": {"pct": null, "resets_at_epoch": future_reset},
                    "primary": {"pct": 20.0, "window_min": 2880, "resets_at_epoch": past_reset},
                    "secondary": {"pct": 15.0, "window_min": 1440}
                },
                "gemini": {
                    "live": false,
                    "ok": true,
                    "stale": false,
                    "checked_at": NOW_ISO,
                    "primary": {"pct": 10.0, "window_min": 300, "resets_at_epoch": future_reset}
                }
            }
        });
        let out = project_quota(&mixed, &T3QuotaConfig::default(), now, None);
        assert_eq!(
            out,
            json!({
                "version": 1,
                "accounts": [
                    {
                        "id": "claude",
                        "label": "Claude",
                        "providerInstanceId": "claudeAgent",
                        "windows": [
                            {
                                "id": "five_hour",
                                "kind": "session",
                                "label": "5-hour window",
                                "usedPercent": 0.0,
                                "resetsAt": "2026-12-06T23:50:00Z"
                            }
                        ]
                    }
                ]
            })
        );

        // Stale, failed (with last_ok), undated, and future-skewed entries are all omitted.
        let bad_entries = json!({
            "updated_at": NOW_ISO,
            "meters": {
                "claude": {
                    "ok": false,
                    "stale": true,
                    "checked_at": NOW_ISO,
                    "error": "stale",
                    "last_ok": {
                        "ok": true,
                        "checked_at": NOW_ISO,
                        "five_hour": {"pct": 22.0, "resets_at_epoch": future_reset}
                    }
                },
                "codex": {
                    "ok": true,
                    "stale": false,
                    // No checked_at or as_of -> undated -> omitted.
                    "five_hour": {"pct": 33.0, "resets_at_epoch": future_reset}
                },
                "gemini": {
                    "ok": true,
                    "stale": false,
                    // Future timestamp beyond skew tolerance -> omitted.
                    "checked_at": "2026-12-06T20:01:00Z",
                    "primary": {"pct": 44.0, "window_min": 300, "resets_at_epoch": future_reset}
                }
            }
        });
        assert_eq!(
            project_quota(&bad_entries, &T3QuotaConfig::default(), now, None),
            json!({"version": 1, "accounts": []})
        );
    }
}
