use super::*;

pub(crate) fn is_demo_object(v: &Value) -> bool {
    v["demo"] == Value::Bool(true)
        || v["mode"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("demo"))
        || v["source"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("demo"))
}

pub(super) fn valid_pct(v: &Value) -> Option<f64> {
    let raw = match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    normalize_utilization_pct(raw).filter(|p| *p <= 100.0)
}

/// Parses a timestamp encoded as an RFC3339 string or a finite positive Unix epoch
/// (in seconds) and returns seconds since the Unix epoch.
pub(crate) fn parse_timestamp_s(raw: &Value) -> Option<f64> {
    match raw {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            let stamp = DateTime::parse_from_rfc3339(trimmed).ok()?;
            Some(stamp.timestamp_millis() as f64 / 1000.0)
        }
        Value::Number(n) => n.as_f64().filter(|t| t.is_finite() && *t > 0.0),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum WindowReading {
    /// Window slot is absent or `null`.
    Absent,
    /// Generic slot (`primary`/`secondary`) did not carry the exact required `window_min`.
    WrongDuration,
    /// Window reset timestamp has passed (`reset_passed == true`, `resets_at_epoch <= now_s`,
    /// or `resets_at <= now_s`).
    Expired,
    /// Window slot is present but unreadable/invalid (bad reset timestamp or invalid/missing `pct`).
    Invalid,
    /// Valid, non-expired utilization percentage.
    Valid(f64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct QuotaWindow {
    pub(crate) pct: f64,
    pub(crate) reset_in_s: Option<f64>,
    // Conflicting or out-of-range resets cannot fall back to reset-less burn controls.
    pub(super) reset_advertised: bool,
}

impl QuotaWindow {
    fn without_reset(pct: f64) -> Self {
        Self {
            pct,
            reset_in_s: None,
            reset_advertised: false,
        }
    }
}

fn read_window(window: &Value, expected_min: Option<u64>, now_s: f64) -> WindowReading {
    if window.is_null() {
        return WindowReading::Absent;
    }
    let Some(obj) = window.as_object() else {
        return WindowReading::Invalid;
    };
    if obj.get("reset_invalid") == Some(&Value::Bool(true)) {
        return WindowReading::Invalid;
    }
    if let Some(want) = expected_min
        && obj.get("window_min").and_then(Value::as_u64) != Some(want)
    {
        return WindowReading::WrongDuration;
    }
    if obj.get("reset_passed") == Some(&Value::Bool(true)) {
        return WindowReading::Expired;
    }
    if let Some(epoch_val) = obj.get("resets_at_epoch").filter(|v| !v.is_null()) {
        let Some(epoch_s) = epoch_val.as_f64().filter(|t| t.is_finite() && *t > 0.0) else {
            return WindowReading::Invalid;
        };
        if epoch_s <= now_s {
            return WindowReading::Expired;
        }
    }
    if let Some(resets_val) = obj.get("resets_at").filter(|v| !v.is_null()) {
        let Some(reset_s) = parse_timestamp_s(resets_val) else {
            return WindowReading::Invalid;
        };
        if reset_s <= now_s {
            return WindowReading::Expired;
        }
    }
    match obj.get("pct").and_then(valid_pct) {
        Some(pct) => WindowReading::Valid(pct),
        None => WindowReading::Invalid,
    }
}

/// Conflicting timestamps leave the percentage usable for normal pacing.
pub(crate) fn window_reset_s(window: &Value) -> Option<f64> {
    let epoch = window["resets_at_epoch"].as_f64();
    let timestamp = parse_timestamp_s(&window["resets_at"]);
    match (epoch, timestamp) {
        (Some(epoch), Some(timestamp)) => {
            ((epoch - timestamp).abs() <= RESET_ROUNDING_TOLERANCE_S)
                .then_some(epoch.max(timestamp))
        }
        _ => epoch.or(timestamp),
    }
}

fn reset_countdown_s(window: &Value, now_s: f64, duration_mins: u64) -> Option<f64> {
    let seconds = window_reset_s(window)? - now_s;
    (seconds <= duration_mins as f64 * SECONDS_PER_MINUTE).then_some(seconds)
}

/// Evaluates structured window slots in order before falling back to a flattened
/// alias field. An expired or invalid structured window fails closed immediately
/// and never falls through to the flattened alias.
fn resolve_window_group(
    slots: &[(&Value, Option<u64>)],
    flattened_alias: &Value,
    duration_mins: u64,
    now_s: f64,
) -> Result<Option<QuotaWindow>, &'static str> {
    for (slot, expected_min) in slots {
        match read_window(slot, *expected_min, now_s) {
            WindowReading::Valid(pct) => {
                return Ok(Some(QuotaWindow {
                    pct,
                    reset_in_s: reset_countdown_s(slot, now_s, duration_mins),
                    reset_advertised: !slot["resets_at"].is_null() || !slot["resets_at_epoch"].is_null(),
                }));
            }
            WindowReading::Expired => return Err("stale_telemetry"),
            WindowReading::Invalid => return Err("unknown_telemetry"),
            WindowReading::Absent | WindowReading::WrongDuration => {}
        }
    }
    Ok(valid_pct(flattened_alias).map(QuotaWindow::without_reset))
}

pub(super) fn is_timestamp_stale(raw: &Value, now: DateTime<Utc>) -> bool {
    let Some(stamp_s) = parse_timestamp_s(raw) else {
        return true;
    };
    let now_s = now.timestamp_millis() as f64 / 1000.0;
    let age_s = now_s - stamp_s;
    age_s > DEFAULT_MAX_TELEMETRY_AGE_S || age_s < -FUTURE_SKEW_S
}

/// Uses the caller-supplied live [`MemorySnapshot`] first when available,
/// falling back to host memory embedded in `status` only when no live sample
/// was supplied.
pub(crate) fn resolve_host_memory(
    status: &Value,
    live_memory: Option<MemorySnapshot>,
) -> Option<MemorySnapshot> {
    if let Some(live) = live_memory {
        return Some(live);
    }
    let parse_mem_obj = |obj: &Value| -> Option<MemorySnapshot> {
        if let (Some(total), Some(avail)) = (
            obj.get("total_bytes").and_then(Value::as_u64),
            obj.get("available_bytes").and_then(Value::as_u64),
        ) {
            return snapshot_from_bytes(total, avail);
        }
        let used_percent = obj
            .get("used_percent")
            .or_else(|| obj.get("ram_used_pct"))
            .and_then(Value::as_f64)?;
        let pressure = classify_used_percent(used_percent)?;
        Some(MemorySnapshot {
            total_bytes: 0,
            available_bytes: 0,
            used_percent,
            pressure,
        })
    };

    parse_mem_obj(&status["host"]["memory"])
        .or_else(|| parse_mem_obj(&status["host_memory"]))
        .or_else(|| {
            let used = status.get("ram_used_pct").and_then(Value::as_f64)?;
            let pressure = classify_used_percent(used)?;
            Some(MemorySnapshot {
                total_bytes: 0,
                available_bytes: 0,
                used_percent: used,
                pressure,
            })
        })
}

pub(super) fn provider_entry(providers: &Value, provider: ProviderKind) -> Option<&Value> {
    let map = providers.as_object()?;
    let keys: &[&str] = match provider {
        ProviderKind::Claude => &["claude", "anthropic", "claudeAgent"],
        ProviderKind::Codex => &["codex", "openai"],
        ProviderKind::Antigravity => &["antigravity", "gemini", "agy"],
        ProviderKind::Bonsai => &["bonsai"],
        ProviderKind::Qwen4 => &["qwen4", "qwen4_local"],
    };
    keys.iter().find_map(|k| map.get(*k))
}

pub(crate) fn provider_is_disabled(providers: &Value, provider: ProviderKind) -> bool {
    provider_entry(providers, provider)
        .and_then(|entry| entry.get("enabled"))
        .is_some_and(|v| v == &Value::Bool(false))
}

/// Marks a disable that applies to one request, such as a policy filter or a failed attempt.
const REQUEST_DISABLED_KEY: &str = "disabled_for_request";

/// False for request filters, which say nothing about the provider itself.
pub(crate) fn provider_is_disabled_by_operator(providers: &Value, provider: ProviderKind) -> bool {
    provider_is_disabled(providers, provider)
        && provider_entry(providers, provider)
            .is_some_and(|entry| entry.get(REQUEST_DISABLED_KEY) != Some(&Value::Bool(true)))
}

/// Set `enabled:false` on one entry. `for_request` keeps it apart from an operator disable.
pub(crate) fn disable_provider_entry(entry: &mut Value, for_request: bool) {
    if !entry.is_object() {
        *entry = serde_json::json!({});
    }
    entry["enabled"] = Value::Bool(false);
    if for_request {
        entry[REQUEST_DISABLED_KEY] = Value::Bool(true);
    }
}

pub(crate) fn provider_caps(providers: &Value, provider: ProviderKind) -> (Option<f64>, Option<f64>) {
    let Some(caps) = provider_entry(providers, provider).and_then(|e| e.get("caps")) else {
        return (None, None);
    };
    (
        valid_pct(&caps["five_hour_pct"]).filter(|p| *p > 0.0),
        valid_pct(&caps["weekly_pct"]).filter(|p| *p > 0.0),
    )
}

pub(crate) enum MeterReading {
    Known {
        session: Option<QuotaWindow>,
        weekly: Option<QuotaWindow>,
        limit_reached: bool,
    },
    Unusable(&'static str),
}

pub(super) fn is_confirmed_weekly_only_codex(meter: &Value) -> bool {
    meter.get("five_hour_applicable") == Some(&Value::Bool(false))
        && meter.get("five_hour").is_none_or(Value::is_null)
        && meter.get("session_pct").is_none_or(Value::is_null)
        && meter
            .get("plan_type")
            .and_then(Value::as_str)
            .is_some_and(crate::meters::is_weekly_only_codex_plan)
        && meter
            .get("advertised_min")
            .and_then(Value::as_array)
            .is_some_and(|mins| mins.as_slice() == [Value::from(10_080_u64)])
}

/// The latest reset among fresh, exhausted windows for a subscription provider.
pub(crate) fn exhausted_reset_ms(
    status: &Value,
    provider: &str,
    now: DateTime<Utc>,
) -> Option<i64> {
    quota_window_reset_ms(status, provider, now, false)
}

/// Schedules defer at the global cap or a provider-reported rate limit with an
/// unambiguous fresh reset. A spent-credit or workspace limit has no such reset.
pub(crate) fn schedule_quota_reset_ms(
    status: &Value,
    provider: &str,
    now: DateTime<Utc>,
) -> Option<i64> {
    quota_window_reset_ms(status, provider, now, true)
}

fn quota_window_reset_ms(
    status: &Value,
    provider: &str,
    now: DateTime<Utc>,
    allow_reported_rate_limit: bool,
) -> Option<i64> {
    if is_demo_object(status) {
        return None;
    }
    let provider = match provider {
        "claude" => ProviderKind::Claude,
        "codex" => ProviderKind::Codex,
        "antigravity" => ProviderKind::Antigravity,
        _ => return None,
    };
    let meter = cloud_meter(status, provider)?;
    let selected = select_quota_windows(meter, provider, now).ok()?;
    let now_s = now.timestamp_millis() as f64 / MILLIS_PER_SECOND;
    // A known exhausted window can establish a hold even when its peer is
    // missing or unusable. Dispatch still requires all applicable windows.
    // A schedule must not spend iterations on a known hard hold. Other
    // callers track actual provider exhaustion, which still means 100%.
    let threshold = if allow_reported_rate_limit { HARD_CAP_PCT } else { QUOTA_EXHAUSTED_PCT };
    let exhausted = [selected.session, selected.weekly]
        .into_iter()
        .filter_map(|result| result.ok().flatten())
        .filter(|window| window.pct >= threshold)
        .filter_map(|window| reset_ms(window.reset_in_s.map(|seconds| now_s + seconds)))
        .max();
    if exhausted.is_some()
        || !allow_reported_rate_limit
        || meter["limit_reached"] != "rate_limit_reached"
    {
        return exhausted;
    }

    // An explicit provider limit can report an unlabeled reset (e.g. Codex
    // primary without window_min). Only use it when all known resets agree.
    let mut resets = ["five_hour", "seven_day", "weekly", "primary", "secondary"]
        .into_iter()
        .filter_map(|key| {
            let window = &meter[key];
            // Unlabelled rate-limit resets are permitted, but a labelled
            // generic slot must describe a window this provider actually uses.
            let expected = match key {
                "five_hour" => SESSION_WINDOW_MINS,
                "primary" if !selected.weekly_only_codex => SESSION_WINDOW_MINS,
                _ => WEEKLY_WINDOW_MINS,
            };
            if matches!(key, "primary" | "secondary") && window.get("window_min").is_some()
                && window["window_min"].as_u64() != Some(expected)
            {
                return None;
            }
            if !matches!(read_window(window, None, now_s), WindowReading::Valid(_)) {
                return None;
            }
            reset_ms(reset_countdown_s(window, now_s, expected).map(|s| now_s + s))
        });
    let first = resets.next()?;
    resets.all(|reset| reset == first).then_some(first)
}

fn reset_ms(reset_s: Option<f64>) -> Option<i64> {
    fw_core::providers::known_reset_at(reset_s)
        .map(|reset| (reset * MILLIS_PER_SECOND).ceil() as i64)
}

pub(crate) fn cloud_meter(status: &Value, provider: ProviderKind) -> Option<&Value> {
    let meters = &status["meters"];
    match provider {
        ProviderKind::Antigravity => meters
            .get("antigravity")
            .or_else(|| meters.get("gemini"))
            .or_else(|| status.get("gemini_meter")),
        _ => meters.get(provider.as_str()),
    }
    .filter(|meter| meter.is_object())
}

struct SelectedQuotaWindows {
    session: Result<Option<QuotaWindow>, &'static str>,
    weekly: Result<Option<QuotaWindow>, &'static str>,
    weekly_only_codex: bool,
}

fn select_quota_windows(
    meter: &Value,
    provider: ProviderKind,
    now: DateTime<Utc>,
) -> Result<SelectedQuotaWindows, &'static str> {
    if is_demo_object(meter) {
        return Err("demo_telemetry");
    }
    if meter["stale"] == Value::Bool(true) {
        return Err("stale_telemetry");
    }
    if meter["ok"] != Value::Bool(true) || meter["reset_invalid"] == Value::Bool(true) {
        return Err("unknown_telemetry");
    }
    if is_timestamp_stale(&meter["as_of"], now) {
        return Err("stale_telemetry");
    }
    if let Some(age_min) = meter.get("age_min").and_then(Value::as_f64)
        && (!age_min.is_finite()
            || age_min * 60.0 > DEFAULT_MAX_TELEMETRY_AGE_S
            || age_min * 60.0 < -FUTURE_SKEW_S)
    {
        return Err("stale_telemetry");
    }

    let now_s = now.timestamp_millis() as f64 / MILLIS_PER_SECOND;
    let session = resolve_window_group(
        &[
            (&meter["five_hour"], None),
            (&meter["primary"], Some(SESSION_WINDOW_MINS)),
        ],
        &meter["session_pct"],
        SESSION_WINDOW_MINS,
        now_s,
    );
    let weekly_only_codex = matches!(session, Ok(None))
        && provider == ProviderKind::Codex
        && is_confirmed_weekly_only_codex(meter);
    let weekly = if weekly_only_codex {
        resolve_window_group(
            &[
                (&meter["weekly"], Some(WEEKLY_WINDOW_MINS)),
                (&meter["primary"], Some(WEEKLY_WINDOW_MINS)),
                (&meter["secondary"], Some(WEEKLY_WINDOW_MINS)),
            ],
            &Value::Null,
            WEEKLY_WINDOW_MINS,
            now_s,
        )
    } else {
        resolve_window_group(
            &[
                (&meter["seven_day"], None),
                (&meter["weekly"], None),
                (&meter["secondary"], Some(WEEKLY_WINDOW_MINS)),
            ],
            &meter["weekly_pct"],
            WEEKLY_WINDOW_MINS,
            now_s,
        )
    };
    Ok(SelectedQuotaWindows {
        session,
        weekly,
        weekly_only_codex,
    })
}

pub(crate) fn read_cloud_meter(status: &Value, provider: ProviderKind, now: DateTime<Utc>) -> MeterReading {
    if provider == ProviderKind::Claude && !status["meters"].is_object() {
        // Minimal legacy status without `meters` map: accept top-level Claude
        // `session_pct` only when status has no error, is not stale, and is not demo.
        if !status["error"].is_null()
            || status["stale"] == Value::Bool(true)
            || status["reset_invalid"] == Value::Bool(true)
        {
            return MeterReading::Unusable("unknown_telemetry");
        }
        if is_timestamp_stale(&status["snapshot_at"], now) {
            return MeterReading::Unusable("stale_telemetry");
        }
        let Some(session_pct) = valid_pct(&status["session_pct"]) else {
            return MeterReading::Unusable("unknown_telemetry");
        };
        let weekly_pct = valid_pct(&status["weekly_pct"]);
        if provider.has_weekly_quota() && weekly_pct.is_none() {
            return MeterReading::Unusable("unknown_telemetry");
        }
        return MeterReading::Known {
            session: Some(QuotaWindow::without_reset(session_pct)),
            weekly: weekly_pct.map(QuotaWindow::without_reset),
            limit_reached: false,
        };
    }
    let Some(meter) = cloud_meter(status, provider) else {
        return MeterReading::Unusable("unknown_telemetry");
    };
    let selected = match select_quota_windows(meter, provider, now) {
        Ok(selected) => selected,
        Err(why) => return MeterReading::Unusable(why),
    };
    let session_pct = match selected.session {
        Ok(None) if !selected.weekly_only_codex => {
            return MeterReading::Unusable("unknown_telemetry");
        }
        Ok(pct) => pct,
        Err(why) => return MeterReading::Unusable(why),
    };
    let weekly_pct = match selected.weekly {
        Ok(pct) => pct,
        Err(why) => return MeterReading::Unusable(why),
    };
    if provider.has_weekly_quota() && weekly_pct.is_none() {
        return MeterReading::Unusable("unknown_telemetry");
    }

    MeterReading::Known {
        session: session_pct,
        weekly: weekly_pct,
        limit_reached: limit_reached_flag(meter),
    }
}

fn limit_reached_flag(meter: &Value) -> bool {
    meter["limit_reached"] == true
        || meter
            .get("limit_reached")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
}

/// True when `status` carries a fresh, non-demo, ok provider meter observation,
/// independent of whether all companion quota windows are populated.
pub(crate) fn meter_is_fresh_ok(
    status: &Value,
    provider: ProviderKind,
    now: DateTime<Utc>,
) -> bool {
    if is_demo_object(status) {
        return false;
    }
    let Some(meter) = cloud_meter(status, provider) else {
        return false;
    };
    select_quota_windows(meter, provider, now).is_ok()
}

/// Independently validated fresh refusal from `meter["limit_reached"]`,
/// even when companion quota windows are missing or unusable.
pub(crate) fn fresh_limit_reached(
    status: &Value,
    provider: ProviderKind,
    now: DateTime<Utc>,
) -> bool {
    meter_is_fresh_ok(status, provider, now)
        && cloud_meter(status, provider).is_some_and(limit_reached_flag)
}

/// The lowest of the global cap, the registry caps and the `saved` 5h and weekly caps.
/// `saved` is already the worker cap when the operator saved none.
pub(super) fn worker_caps(providers: &Value, provider: ProviderKind, saved: (f64, f64)) -> (f64, f64) {
    let (session, weekly) = provider_caps(providers, provider);
    let effective = |cap: Option<f64>, saved: f64| cap.unwrap_or(HARD_CAP_PCT).min(HARD_CAP_PCT).min(saved);
    (effective(session, saved.0), effective(weekly, saved.1))
}

pub(crate) fn worker_capped(status: &Value, providers: &Value, name: &str, now: DateTime<Utc>) -> bool {
    ProviderKind::ALL.into_iter().filter(|p| p.has_weekly_quota())
        .find(|p| crate::web_host_routes::provider_name_aliases(p.as_str()).contains(&name))
        .is_some_and(|kind| {
            is_demo_object(status)
                || check_cloud_quota(providers, kind, &read_cloud_meter(status, kind, now), Some(status)).is_err()
        })
}

pub(crate) fn known_quota_exhausted(
    status: &Value,
    provider: ProviderKind,
    now: DateTime<Utc>,
) -> bool {
    if is_demo_object(status) || !provider.has_weekly_quota() {
        return false;
    }
    if provider == ProviderKind::Claude && !status["meters"].is_object() {
        if !status["error"].is_null()
            || status["stale"] == Value::Bool(true)
            || status["reset_invalid"] == Value::Bool(true)
            || is_timestamp_stale(&status["snapshot_at"], now)
        {
            return false;
        }
        return [
            valid_pct(&status["session_pct"]),
            valid_pct(&status["weekly_pct"]),
        ]
        .into_iter()
        .flatten()
        .any(|pct| pct >= QUOTA_EXHAUSTED_PCT);
    }
    let Some(meter) = cloud_meter(status, provider) else {
        return false;
    };
    let Ok(selected) = select_quota_windows(meter, provider, now) else {
        return false;
    };
    // Preserve an exhausted window or explicit limit flag even when the
    // companion window reading is missing or unusable.
    limit_reached_flag(meter)
        || [selected.session, selected.weekly]
            .into_iter()
            .filter_map(|result| result.ok().flatten())
            .any(|w| w.pct >= QUOTA_EXHAUSTED_PCT)
}

fn default_pre_reset_burn_window_mins(provider: ProviderKind) -> u64 {
    if provider == ProviderKind::Claude {
        DEFAULT_PRE_RESET_BURN_WINDOW_MINS
    } else {
        MIN_PRE_RESET_BURN_WINDOW_MINS
    }
}

fn pre_reset_burn_window_mins_with_toggles(
    status: &Value,
    toggles: Option<&ToggleState>,
    provider: ProviderKind,
) -> u64 {
    let configured = match toggles {
        Some(state) => crate::web_host_routes::provider_name_aliases(provider.as_str())
            .iter()
            .find_map(|&key| state.provider_pacing.get(key)?.pre_reset_burn_window_mins),
        None => provider_entry(&status["provider_pre_reset_burn_windows"], provider)
            .and_then(Value::as_u64),
    };
    configured.unwrap_or_else(|| default_pre_reset_burn_window_mins(provider))
}

pub(super) fn pre_reset_burn_window_mins(status: &Value, provider: ProviderKind) -> u64 {
    pre_reset_burn_window_mins_with_toggles(status, None, provider)
}

pub(crate) fn meter_observation_s(status: &Value, provider: ProviderKind, now_s: f64) -> Option<f64> {
    let meter = cloud_meter(status, provider)?;
    fw_core::pacing::meter_observation_s(
        status.as_object()?, meter.as_object()?, provider.as_str(), now_s, parse_timestamp_s,
    )
}

pub(super) fn pre_reset_burn_active(
    status: &Value,
    provider: ProviderKind,
    reading: &MeterReading,
    now: DateTime<Utc>,
) -> Option<bool> {
    pre_reset_burn_active_with_toggles(status, None, provider, reading, now)
}

pub(crate) fn pre_reset_burn_active_with_toggles(
    status: &Value,
    toggles: Option<&ToggleState>,
    provider: ProviderKind,
    reading: &MeterReading,
    now: DateTime<Utc>,
) -> Option<bool> {
    if toggles.is_none() && status["pre_reset_burn_settings_unavailable"] == true {
        return None;
    }
    let window_mins = pre_reset_burn_window_mins_with_toggles(status, toggles, provider);
    if window_mins == MIN_PRE_RESET_BURN_WINDOW_MINS {
        return Some(false);
    }
    let MeterReading::Known {
        session,
        weekly,
        limit_reached,
    } = reading
    else {
        return None;
    };
    if *limit_reached
        || [session, weekly].into_iter().flatten().any(|w| w.pct >= HARD_CAP_PCT)
    {
        return Some(false);
    }
    let now_s = now.timestamp_millis() as f64 / MILLIS_PER_SECOND;
    let age_s = now_s - meter_observation_s(status, provider, now_s)?;
    let mut active = false;
    for (window, minutes) in [(session, SESSION_WINDOW_MINS), (weekly, WEEKLY_WINDOW_MINS)] {
        if let Some(window) = window {
            active |= pre_reset_burn_window_state(
                window.reset_in_s?, age_s, minutes as f64, window_mins,
            )?;
        }
    }
    Some(active)
}
