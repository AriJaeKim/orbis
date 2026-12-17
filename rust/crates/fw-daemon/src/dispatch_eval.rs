//! Deterministic `<1ms` zero-token task evaluation and model/provider routing.
//!
//! Evaluates a [`DispatchEvalRequest`] against the live daemon snapshot meters,
//! provider registry metadata, and host physical RAM pressure without network
//! calls, subprocesses, or LLM tokens.
//!
//! Safety invariants:
//! - **Fail-closed telemetry:** missing, `ok: false`, stale, expired, demo, or
//!   out-of-range meters are never coerced to `0%`.
//! - **5-hour 85% review reserve:** non-review tasks (`implementation`, `fix`,
//!   `mechanical`, `research`) hold any metered provider with `session_pct >= 85%`
//!   (`session_review_reserve`); review-class tasks can use the reserve. A verified
//!   pre-reset burn window lifts the default reserve and 99% cap. Configured hard
//!   caps, explicit holds and 100% exhaustion still block work.
//! - **Blind review isolation:** when `task_kind == blind_review`,
//!   `author_provider` is required (held with `missing_author_provider` when
//!   omitted or `null`), and `author_provider` is never recommended or used as
//!   fallback.
//! - **High-risk path auto-escalation:** touching sensitive areas (`updater`,
//!   `hooks`, `auth`, `secrets`, `install`, `neon_merge`, `gate_queue`,
//!   `migrations`, `deploy`) automatically escalates `risk_level` to `high`.
//! - **Task-aligned model catalog:** eliminates "always flagship high" habits
//!   and never recommends forbidden models such as `gemini-4-carbon`.
#![forbid(unsafe_code)]

pub(crate) mod usage;
mod models;
pub(crate) mod ml_isolation;
#[cfg(test)]
mod ml_isolation_tests;
mod request;
pub(crate) use models::{ASTRA_MODEL, TERRA_MODEL, model_for, select_tier};
use models::{tier_tiebreak_rank, worker_model};

use crate::{
    host::{MemoryPressure, MemorySnapshot, classify_used_percent, snapshot_from_bytes},
    toggles::ToggleState,
};
use chrono::{DateTime, Utc};
use fw_core::{
    maximize_usage::DEFAULT_MAX_TELEMETRY_AGE_S,
    pacing::{
        DEFAULT_PRE_RESET_BURN_WINDOW_MINS, MAX_PRE_RESET_BURN_WINDOW_MINS,
        MIN_PRE_RESET_BURN_WINDOW_MINS, QUOTA_EXHAUSTED_PCT, in_pre_reset_burn_window,
    },
    routing_receipt::{RouteCandidate, prepare_eligible_menu},
    source_utilization::normalize_utilization_pct,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum JSON request body size accepted by `POST /v1/dispatch/evaluate` (16 KiB).
pub const MAX_DISPATCH_EVAL_BODY_BYTES: usize = 16 * 1024;

/// 5-hour session utilization percent at or above which non-review tasks hold a
/// metered provider to preserve headroom for reviews and verification.
pub const SESSION_REVIEW_RESERVE_PCT: f64 = 85.0;

/// Hard session/weekly utilization cap matching Fleet Watch's 99% hold ceiling.
pub const HARD_CAP_PCT: f64 = 99.0;

/// Maximum tolerated future clock skew on meter timestamps, in seconds.
const FUTURE_SKEW_S: f64 = 300.0;
const SESSION_WINDOW_MINS: u64 = 300;
const WEEKLY_WINDOW_MINS: u64 = 10_080;
const SECONDS_PER_MINUTE: f64 = 60.0;
const MILLIS_PER_SECOND: f64 = 1000.0;
const RESET_ROUNDING_TOLERANCE_S: f64 = 1.0;

/// Models that must never be recommended by the deterministic evaluator.
pub const FORBIDDEN_MODELS: [&str; 1] = ["gemini-4-carbon"];

/// Path markers that automatically escalate `risk_level` to `high`.
pub const HIGH_RISK_PATH_MARKERS: [&str; 13] = [
    "updater",
    "updates",
    "update",
    "install",
    "release",
    "rollback",
    "hooks",
    "auth",
    "secrets",
    "neon_merge",
    "gate_queue",
    "migrations",
    "deploy",
];

pub use fw_contract::dispatch::{DispatchTaskKind as TaskKind, RiskLevel, ScopeSize};
pub use fw_core::policy_eval::compute::ProviderKind;

pub use fw_core::family_adapter::Effort as EffortLevel;

/// Internal model tier derived from task kind, escalated risk, and scope size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelTier {
    Flagship,
    MidWeight,
    Lightweight,
}

/// Request payload for `POST /v1/dispatch/evaluate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchEvalRequest {
    pub task_kind: TaskKind,
    pub risk_level: RiskLevel,
    #[serde(default)]
    pub scope_size: Option<ScopeSize>,
    #[serde(default, alias = "author")]
    pub author_provider: Option<ProviderKind>,
    #[serde(default)]
    pub touched_paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touches_ml: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_context: Option<String>,
}

/// Backup provider/model recommendation when more than one provider is eligible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackRoute {
    pub provider: ProviderKind,
    pub model: String,
    pub effort: EffortLevel,
}

/// Per-provider evaluation trace returned in [`DispatchDecision::considered_providers`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderConsideration {
    pub provider: ProviderKind,
    pub eligible: bool,
    pub model: Option<String>,
    pub effort: Option<EffortLevel>,
    pub session_pct: Option<f64>,
    pub weekly_pct: Option<f64>,
    pub reason: String,
}

/// Compare only eligible candidates. The shadow winner never overrides a pin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadowRouting {
    pub baseline: ProviderKind,
    pub suggested: ProviderKind,
    pub selected: ProviderKind,
    pub sample_count: usize,
    pub demoted: Vec<ProviderKind>,
    pub recovery_probe: Option<FallbackRoute>,
}

/// Structured routing decision returned by `POST /v1/dispatch/evaluate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DispatchDecision {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<ShadowRouting>,
    pub allowed: bool,
    pub provider: Option<ProviderKind>,
    pub model: Option<String>,
    pub effort: Option<EffortLevel>,
    pub effective_risk: RiskLevel,
    pub escalated_risk: bool,
    pub reason: String,
    pub considered_providers: Vec<ProviderConsideration>,
    pub fallback: Option<FallbackRoute>,
    #[serde(default)]
    pub eligible_fallbacks: Vec<FallbackRoute>,
}

/// Returns `true` when `path` touches any high-risk marker in [`HIGH_RISK_PATH_MARKERS`].
#[must_use]
pub fn is_high_risk_path(path: &str) -> bool {
    // Fold the neon-merge and gate-queue aliases into the canonical markers.
    let normalized = path.trim().replace('-', "_").to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    if HIGH_RISK_PATH_MARKERS.iter().any(|&marker| {
        !matches!(marker, "auth" | "update" | "updates" | "install") && normalized.contains(marker)
    }) {
        return true;
    }
    // Check `auth`, `update`/`updates`, and `install`/`installer` at token boundaries so
    // `auth.rs`, `auth/login.ts`, `auth_guard.rs`, `oauth.rs`, `desktop/src-tauri/src/updates.rs`,
    // `self_update.ps1`, `tools/install.py`, `scripts/install_daemon.ps1`, and `src/installer/mod.rs`
    // escalate while unrelated words like `author.rs`, `updated_at.rs`, or `installments.rs` do not.
    normalized.split(['/', '\\', '.', '_']).any(|tok| {
        HIGH_RISK_PATH_MARKERS.contains(&tok) || matches!(
            tok,
            "oauth"
                | "oauth2"
                | "authn"
                | "authz"
                | "reauth"
                | "unauth"
                | "selfupdate"
                | "autoupdate"
                | "installer"
                | "installers"
                | "uninstall"
                | "uninstaller"
                | "reinstall"
                | "preinstall"
                | "postinstall"
        )
    })
}

/// Returns the `(effective_risk, escalated_risk)` pair for a request.
#[must_use]
pub fn resolve_risk(req: &DispatchEvalRequest) -> (RiskLevel, bool) {
    let touches_high_risk = req
        .touched_paths
        .as_deref()
        .is_some_and(|paths| paths.iter().any(|p| is_high_risk_path(p)));
    if touches_high_risk && req.risk_level != RiskLevel::High {
        (RiskLevel::High, true)
    } else {
        (req.risk_level, false)
    }
}

pub(crate) fn is_demo_object(v: &Value) -> bool {
    v["demo"] == Value::Bool(true)
        || v["mode"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("demo"))
        || v["source"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("demo"))
}

fn valid_pct(v: &Value) -> Option<f64> {
    let raw = match v {
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    normalize_utilization_pct(raw).filter(|p| *p <= 100.0)
}

/// Parses a timestamp encoded as an RFC3339 string or a finite positive Unix epoch
/// (in seconds) and returns seconds since the Unix epoch.
fn parse_timestamp_s(raw: &Value) -> Option<f64> {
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
struct QuotaWindow {
    pct: f64,
    reset_in_s: Option<f64>,
}

impl QuotaWindow {
    fn without_reset(pct: f64) -> Self {
        Self {
            pct,
            reset_in_s: None,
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
fn window_reset_s(window: &Value) -> Option<f64> {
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
                }));
            }
            WindowReading::Expired => return Err("stale_telemetry"),
            WindowReading::Invalid => return Err("unknown_telemetry"),
            WindowReading::Absent | WindowReading::WrongDuration => {}
        }
    }
    Ok(valid_pct(flattened_alias).map(QuotaWindow::without_reset))
}

fn is_timestamp_stale(raw: &Value, now: DateTime<Utc>) -> bool {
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

fn provider_entry(providers: &Value, provider: ProviderKind) -> Option<&Value> {
    let map = providers.as_object()?;
    let keys: &[&str] = match provider {
        ProviderKind::Claude => &["claude", "anthropic"],
        ProviderKind::Codex => &["codex", "openai"],
        ProviderKind::Antigravity => &["antigravity", "gemini"],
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

fn provider_caps(providers: &Value, provider: ProviderKind) -> (Option<f64>, Option<f64>) {
    let Some(caps) = provider_entry(providers, provider).and_then(|e| e.get("caps")) else {
        return (None, None);
    };
    (
        valid_pct(&caps["five_hour_pct"]).filter(|p| *p > 0.0),
        valid_pct(&caps["weekly_pct"]).filter(|p| *p > 0.0),
    )
}

enum MeterReading {
    Known {
        session: Option<QuotaWindow>,
        weekly: Option<QuotaWindow>,
        limit_reached: bool,
    },
    Unusable(&'static str),
}

fn is_confirmed_weekly_only_codex(meter: &Value) -> bool {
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

/// Schedules can also defer on a provider-reported rate limit when it has an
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
    let exhausted = [selected.session, selected.weekly]
        .into_iter()
        .filter_map(|result| result.ok().flatten())
        .filter(|window| window.pct >= QUOTA_EXHAUSTED_PCT)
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
            if matches!(key, "primary" | "secondary") && window.get("window_min").is_some() {
                let expected = if key == "secondary" || selected.weekly_only_codex {
                    WEEKLY_WINDOW_MINS
                } else {
                    SESSION_WINDOW_MINS
                };
                if window["window_min"].as_u64() != Some(expected) {
                    return None;
                }
            }
            if !matches!(read_window(window, None, now_s), WindowReading::Valid(_)) {
                return None;
            }
            reset_ms(window_reset_s(window))
        });
    let first = resets.next()?;
    resets.all(|reset| reset == first).then_some(first)
}

fn reset_ms(reset_s: Option<f64>) -> Option<i64> {
    fw_core::providers::known_reset_at(reset_s)
        .map(|reset| (reset * MILLIS_PER_SECOND).ceil() as i64)
}

fn cloud_meter(status: &Value, provider: ProviderKind) -> Option<&Value> {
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

fn read_cloud_meter(status: &Value, provider: ProviderKind, now: DateTime<Utc>) -> MeterReading {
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

    let limit_reached = meter
        .get("limit_reached")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"));

    MeterReading::Known {
        session: session_pct,
        weekly: weekly_pct,
        limit_reached,
    }
}

pub(crate) fn known_quota_exhausted(
    status: &Value,
    provider: ProviderKind,
    now: DateTime<Utc>,
) -> bool {
    if is_demo_object(status) || !provider.has_weekly_quota() {
        return false;
    }
    match read_cloud_meter(status, provider, now) {
        MeterReading::Known {
            session,
            weekly,
            limit_reached,
        } => {
            limit_reached
                || [session, weekly]
                    .into_iter()
                    .flatten()
                    .any(|w| w.pct >= QUOTA_EXHAUSTED_PCT)
        }
        MeterReading::Unusable(_) => false,
    }
}

fn pre_reset_burn_window_mins(status: &Value, provider: ProviderKind) -> u64 {
    provider_entry(&status["provider_pre_reset_burn_windows"], provider)
        .and_then(Value::as_u64)
        .unwrap_or({
            if provider == ProviderKind::Claude {
                DEFAULT_PRE_RESET_BURN_WINDOW_MINS
            } else {
                MIN_PRE_RESET_BURN_WINDOW_MINS
            }
        })
}

fn pre_reset_burn_active(
    status: &Value,
    provider: ProviderKind,
    reading: &MeterReading,
) -> Option<bool> {
    if status["pre_reset_burn_settings_unavailable"] == true {
        return None;
    }
    let window_mins = pre_reset_burn_window_mins(status, provider);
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
    let windows = [*session, *weekly];
    let windows = windows.iter().flatten();
    if *limit_reached || windows.clone().any(|w| w.pct >= QUOTA_EXHAUSTED_PCT) {
        return Some(false);
    }
    if windows.clone().any(|w| w.reset_in_s.is_none()) {
        return None;
    }
    Some(
        windows
            .filter_map(|w| w.reset_in_s)
            .any(|seconds| in_pre_reset_burn_window(seconds, window_mins)),
    )
}

pub(crate) fn overlay_pre_reset_burn_windows(status: &mut Value, toggles: &ToggleState) {
    if let Some(obj) = status.as_object_mut() {
        obj.insert(
            "model_burn_modes".into(),
            Value::Object(crate::toggles::pace_models(toggles).into_iter().filter_map(|row| {
                Some((row["model"].as_str()?.to_owned(), row["burn_mode"].clone()))
            }).collect()),
        );
        obj.insert(
            "provider_pre_reset_burn_windows".into(),
            Value::Object(
                toggles
                    .provider_pacing
                    .iter()
                    .filter_map(|(provider, pacing)| {
                        Some((provider.clone(), pacing.pre_reset_burn_window_mins?.into()))
                    })
                    .collect(),
            ),
        );
    }
}

pub(crate) fn pre_reset_burn_status(
    status: &Value,
    providers: &Value,
    now: DateTime<Utc>,
) -> Value {
    let mut rows = serde_json::Map::new();
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let reading = if is_demo_object(status) {
            MeterReading::Unusable("demo_telemetry")
        } else {
            read_cloud_meter(status, provider, now)
        };
        let capped_or_held =
            crate::web_host_routes::endpoint_is_held(status, providers, None, provider.as_str())
                || provider_is_disabled(providers, provider)
                || match &reading {
                    MeterReading::Known {
                        session, weekly, ..
                    } => {
                        let (session_cap, weekly_cap) = provider_caps(providers, provider);
                        session
                            .zip(session_cap)
                            .is_some_and(|(window, cap)| window.pct >= cap)
                            || weekly
                                .zip(weekly_cap)
                                .is_some_and(|(window, cap)| window.pct >= cap)
                    }
                    MeterReading::Unusable(_) => false,
                };
        rows.insert(
            provider.as_str().into(),
            serde_json::json!({
                "pre_reset_burn_window_mins": pre_reset_burn_window_mins(status, provider),
                "pre_reset_burn_active": if capped_or_held {
                    Some(false)
                } else {
                    pre_reset_burn_active(status, provider, &reading)
                },
            }),
        );
    }
    serde_json::json!({
        "providers": rows,
        "min_window_mins": MIN_PRE_RESET_BURN_WINDOW_MINS,
        "max_window_mins": MAX_PRE_RESET_BURN_WINDOW_MINS,
    })
}

pub(crate) fn check_local_online(
    provider: ProviderKind,
    status: &Value,
    providers: &Value,
    now: DateTime<Utc>,
) -> Result<(), &'static str> {
    let offline = if provider == ProviderKind::Qwen4 { "qwen4_offline" } else { "bonsai_offline" };
    let check_obj = |obj: &Value| -> Option<Result<(), &'static str>> {
        if !obj.is_object() {
            return None;
        }
        if is_demo_object(obj) {
            return Some(Err("demo_telemetry"));
        }
        if obj["stale"] == Value::Bool(true) || is_timestamp_stale(&obj["as_of"], now) {
            return Some(Err("stale_telemetry"));
        }
        if obj["ok"] == Value::Bool(false)
            || obj["online"] == Value::Bool(false)
            || obj["running"] == Value::Bool(false)
            || obj["reachable"] == Value::Bool(false)
            || obj["healthy"] == Value::Bool(false)
        {
            return Some(Err(offline));
        }
        if obj["ok"] == Value::Bool(true)
            || obj["online"] == Value::Bool(true)
            || obj["running"] == Value::Bool(true)
            || obj["healthy"] == Value::Bool(true)
            || matches!(
                obj.get("state").and_then(Value::as_str),
                Some("active" | "warm_idle" | "online" | "ready")
            )
        {
            return Some(Ok(()));
        }
        Some(Err(offline))
    };

    if let Some(res) = status
        .get("meters")
        .and_then(|m| m.get(provider.as_str()))
        .and_then(check_obj)
    {
        return res;
    }
    if let Some(res) = status.get(provider.as_str()).and_then(check_obj) {
        return res;
    }
    if let Some(res) = provider_entry(providers, provider).and_then(check_obj) {
        return res;
    }
    Err(offline)
}

fn pct_to_bps(pct: f64) -> u32 {
    (pct.clamp(0.0, 100.0) * 100.0).round() as u32
}

struct RankedChoice {
    provider: ProviderKind,
    model: &'static str,
    effort: EffortLevel,
    /// `0` for unmetered local Bonsai, `1` for metered cloud providers.
    is_metered: u8,
    auto_burn: bool,
    effective_util_bps: u32,
    session_bps: u32,
    weekly_bps: u32,
    tiebreak: usize,
}

/// Evaluates a dispatch request deterministically at `now` with an optional
/// live [`MemorySnapshot`] (takes precedence over host memory embedded in `status`).
#[must_use]
pub fn evaluate_at(
    req: &DispatchEvalRequest,
    status: &Value,
    providers: &Value,
    host_memory: Option<MemorySnapshot>,
    now: DateTime<Utc>,
) -> DispatchDecision {
    evaluate_for_tier(
        req,
        status,
        providers,
        host_memory,
        now,
        TierSelection::default(),
        |_| true,
    )
}

#[derive(Default)]
pub(crate) struct TierSelection<'a> {
    pub is_orchestrator: bool,
    pub tier: Option<ModelTier>,
    pub rule: Option<&'a crate::auto_task_routing::AutoRoutingRule>,
    pub policy: Option<&'a crate::auto_router::AutoRoutePolicy>,
}

pub(crate) fn evaluate_for_tier(
    req: &DispatchEvalRequest,
    status: &Value,
    providers: &Value,
    host_memory: Option<MemorySnapshot>,
    now: DateTime<Utc>,
    selection: TierSelection<'_>,
    allows_provider: impl Fn(ProviderKind) -> bool,
) -> DispatchDecision {
    let (mut effective_risk, mut escalated_risk) = resolve_risk(req);
    if selection.policy.is_some_and(|p| p.is_high_risk) && effective_risk != RiskLevel::High {
        effective_risk = RiskLevel::High;
        escalated_risk = true;
    }
    let tier = selection
        .tier
        .unwrap_or_else(|| select_tier(req.task_kind, effective_risk, req.effective_scope()));
    let ram = resolve_host_memory(status, host_memory);
    let ram_critical = ram.is_some_and(|m| m.pressure == MemoryPressure::Critical);
    let snapshot_demo = is_demo_object(status);
    let missing_author_provider =
        req.task_kind == TaskKind::BlindReview && req.author_provider.is_none();

    let exclude_claude = selection.policy.is_none_or(|p| p.claude_ml_context_isolation)
        && (req.has_ml_context()
            || selection.policy.and_then(|p| p.task.as_ref()).is_some_and(DispatchEvalRequest::has_ml_context));
    let mut considerations = Vec::with_capacity(ProviderKind::ALL.len());
    let mut route_candidates = Vec::with_capacity(ProviderKind::ALL.len());
    let mut ranked = Vec::new();

    for provider in ProviderKind::ALL {
        let model_pair = worker_model(provider, tier, req, selection.rule, selection.policy.is_some_and(|p| p.ml_isolation()));
        let (model_name, effort) = match model_pair {
            Some((m, e)) => (Some(m.to_owned()), Some(e)),
            None => (None, None),
        };

        // Track host-menu eligibility gates for fw_core::routing_receipt reuse.
        let mut installed = true;
        let mut enabled = true;
        let mut login_valid = true;
        let mut within_budget = true;
        let mut within_quota = true;
        let mut session_pct = None;
        let mut weekly_pct = None;
        let mut reject_reason: Option<&'static str> = None;
        let mut auto_burn = false;

        if provider == ProviderKind::Claude && exclude_claude {
            enabled = false;
            reject_reason = Some("claude_ml_context_excluded");
        } else if snapshot_demo {
            login_valid = false;
            reject_reason = Some("demo_telemetry");
        } else if ram_critical {
            within_budget = false;
            reject_reason = Some("host_ram_critical");
        } else if missing_author_provider {
            within_quota = false;
            reject_reason = Some("missing_author_provider");
        } else if req.task_kind == TaskKind::BlindReview && req.author_provider == Some(provider) {
            within_quota = false;
            reject_reason = Some("blind_review_same_provider");
        } else if model_pair.is_none() {
            within_budget = false;
            reject_reason = Some("tier_mismatch");
        } else if !selection.is_orchestrator
            && crate::web_host_routes::endpoint_is_held(status, providers, None, provider.as_str())
        {
            within_quota = false;
            reject_reason = Some("provider_pacing_hold");
        } else if !allows_provider(provider) || provider_is_disabled(providers, provider)
            || selection.policy.is_some_and(|p| !crate::managed::allows(p.managed.as_ref(), provider.as_str()))
        {
            enabled = false;
            reject_reason = Some("provider_disabled");
        } else if provider == ProviderKind::Qwen4 && ram.is_none_or(|m| m.used_percent >= f64::from(fw_core::policy_eval::compute::LOCAL_RAM_CEILING_PCT)) {
            within_budget = false;
            reject_reason = Some("local_ram_unavailable");
        } else if !provider.has_weekly_quota() {
            match check_local_online(provider, status, providers, now) {
                Ok(()) => {}
                Err(why) => {
                    installed = false;
                    login_valid = false;
                    reject_reason = Some(why);
                }
            }
        } else {
            let reading = read_cloud_meter(status, provider, now);
            auto_burn = pre_reset_burn_active(status, provider, &reading) == Some(true);
            match reading {
                MeterReading::Unusable(why) => {
                    login_valid = false;
                    reject_reason = Some(why);
                }
                MeterReading::Known {
                    session,
                    weekly,
                    limit_reached,
                } => {
                    session_pct = session.map(|w| w.pct);
                    weekly_pct = weekly.map(|w| w.pct);
                    let (cfg_five_cap, cfg_week_cap) = provider_caps(providers, provider);
                    let ceiling = if auto_burn {
                        QUOTA_EXHAUSTED_PCT
                    } else {
                        HARD_CAP_PCT
                    };
                    let hard_session = cfg_five_cap.map_or(ceiling, |cap| cap.min(ceiling));
                    let hard_week = cfg_week_cap.map_or(ceiling, |cap| cap.min(ceiling));

                    if provider.has_weekly_quota() && weekly_pct.is_none() {
                        login_valid = false;
                        reject_reason = Some("unknown_telemetry");
                    } else if !selection.is_orchestrator && (limit_reached
                        || session_pct.is_some_and(|s| s >= hard_session)
                        || weekly_pct.is_some_and(|w| w >= hard_week))
                    {
                        within_quota = false;
                        reject_reason = Some("hard_cap");
                    } else if !selection.is_orchestrator && !auto_burn
                        && !req.task_kind.is_review_class()
                        && session_pct.is_some_and(|s| s >= SESSION_REVIEW_RESERVE_PCT)
                    {
                        within_quota = false;
                        reject_reason = Some("session_review_reserve");
                    }
                }
            }
        }

        let candidate_id = format!(
            "{}:{}",
            provider.as_str(),
            model_name.as_deref().unwrap_or("none")
        );
        route_candidates.push(RouteCandidate {
            id: candidate_id.clone(),
            provider: provider.as_str().to_owned(),
            model: model_name.clone().unwrap_or_default(),
            installed,
            enabled,
            login_valid,
            within_budget,
            within_quota,
        });

        let eligible = reject_reason.is_none();
        considerations.push(ProviderConsideration {
            provider,
            eligible,
            model: model_name,
            effort,
            session_pct,
            weekly_pct,
            reason: reject_reason.unwrap_or("eligible").to_owned(),
        });

        if eligible && let Some((m, e)) = model_pair {
            let (is_metered, eff_bps, sess_bps, week_bps) = if !provider.has_weekly_quota() {
                (0, 0, 0, 0)
            } else {
                let w = weekly_pct.unwrap_or(100.0);
                let s = session_pct.unwrap_or(w);
                let eff = session_pct.map_or(w, |sess| sess.max(w));
                (1, pct_to_bps(eff), pct_to_bps(s), pct_to_bps(w))
            };
            ranked.push((
                candidate_id,
                RankedChoice {
                    provider,
                    model: m,
                    effort: e,
                    is_metered,
                    // Model preferences affect ranking only, after eligibility checks.
                    auto_burn: auto_burn || status["model_burn_modes"][m] == true,
                    effective_util_bps: eff_bps,
                    session_bps: sess_bps,
                    weekly_bps: week_bps,
                    tiebreak: tier_tiebreak_rank(tier, provider),
                },
            ));
        }
    }

    // Re-filter against fw-core's host-owned eligible menu contract.
    let menu = prepare_eligible_menu(&route_candidates);
    let menu_ids: std::collections::BTreeSet<&str> = menu.iter().map(|c| c.id.as_str()).collect();
    ranked.retain(|(id, _)| menu_ids.contains(id.as_str()));

    let priority = |c: &RankedChoice| {
        (
            !c.auto_burn,
            c.is_metered,
            c.effective_util_bps,
            c.session_bps,
            c.weekly_bps,
        )
    };
    ranked.sort_by_key(|(_, c)| (priority(c), c.tiebreak));
    if let Some(policy) = selection.policy {
        for peers in ranked.chunk_by_mut(|a, b| priority(&a.1) == priority(&b.1)) {
            policy.calibration.break_tie(peers, |(_, c)| {
                (c.provider.as_str().to_owned(), c.model.to_owned())
            });
            // Preserve burn and quota priority, then calibration on equal drift.
            if peers.len() > 1 && !policy.drift.is_empty() {
                let score = |c: &RankedChoice| policy.drift_score(c.provider.as_str(), c.model, 1.0);
                peers.sort_by(|(_, a), (_, b)| score(b).total_cmp(&score(a)));
            }
        }
    }

    let mut shadow = None;
    if let Some(policy) = selection.policy
        && let Some((_, baseline)) = ranked.first()
        && selection.rule.and_then(|rule| rule.pinned_provider()).is_none()
    {
        use crate::model_drift::routing::GatewayHealth;
        let feedback = &policy.feedback;
        let baseline = baseline.provider;
        let health = |p| feedback.health.get(&p).copied().unwrap_or(GatewayHealth::Normal);
        let demoted: Vec<_> = ranked.iter().map(|(_, c)| c.provider)
            .filter(|&p| health(p) != GatewayHealth::Normal).collect();
        let sample_count = ranked.iter().filter_map(|(_, c)| {
            feedback.quality.get(&(c.provider, c.model.into())).map(|&(_, n)| n)
        }).sum();
        if sample_count > 0 || !demoted.is_empty() {
            let recovery_probe = ranked.iter().find(|(_, c)| health(c.provider) == GatewayHealth::ProbeDue)
                .map(|(_, c)| FallbackRoute {provider:c.provider, model:c.model.into(), effort:c.effort});
            let quality = |c: &RankedChoice| {
                const NEUTRAL_BPS: u32 = 5_000;
                std::cmp::Reverse(feedback.score(c.provider, c.model).unwrap_or(NEUTRAL_BPS))
            };
            // Quality breaks utilization ties. A gateway outage demotes the provider across tiers.
            ranked.sort_by_key(|(_, c)| (health(c.provider) != GatewayHealth::Normal, priority(c), quality(c)));
            let selected = ranked[0].1.provider;
            let suggested = ranked.iter().min_by_key(|(_, c)| (health(c.provider) != GatewayHealth::Normal, quality(c)))
                .expect("nonempty eligible set").1.provider;
            shadow = Some(ShadowRouting {baseline, selected, suggested, sample_count, demoted, recovery_probe});
        }
    }
    if let Some((_, primary)) = ranked.first() {
        let eligible_fallbacks: Vec<_> = ranked.iter().skip(1).map(|(_, fb)| FallbackRoute {
            provider: fb.provider,
            model: fb.model.to_owned(),
            effort: fb.effort,
        }).collect();
        let reason = if primary.provider == ProviderKind::Bonsai {
            "selected_local_bonsai"
        } else if escalated_risk {
            "selected_flagship_escalated_risk"
        } else if primary.provider == ProviderKind::Qwen4 {
            "selected_local_qwen4"
        } else {
            match tier {
                ModelTier::Flagship if effective_risk == RiskLevel::High => "selected_flagship_high_risk",
                ModelTier::Flagship => "selected_complex",
                ModelTier::MidWeight => "selected_midweight",
                ModelTier::Lightweight => "selected_lightweight",
            }
        };
        DispatchDecision {
            shadow,
            allowed: true,
            provider: Some(primary.provider),
            model: Some(primary.model.to_owned()),
            effort: Some(primary.effort),
            effective_risk,
            escalated_risk,
            reason: reason.to_owned(),
            considered_providers: considerations,
            fallback: eligible_fallbacks.first().cloned(),
            eligible_fallbacks,
        }
    } else {
        let reason = summarize_hold_reason(
            snapshot_demo,
            ram_critical,
            missing_author_provider,
            &considerations,
        );
        DispatchDecision {
            shadow: None,
            allowed: false,
            provider: None,
            model: None,
            effort: None,
            effective_risk,
            escalated_risk,
            reason: reason.to_owned(),
            considered_providers: considerations,
            fallback: None,
            eligible_fallbacks: Vec::new(),
        }
    }
}

fn summarize_hold_reason(
    snapshot_demo: bool,
    ram_critical: bool,
    missing_author_provider: bool,
    considerations: &[ProviderConsideration],
) -> &'static str {
    if snapshot_demo {
        return "demo_telemetry";
    }
    if ram_critical {
        return "host_ram_critical";
    }
    if missing_author_provider {
        return "missing_author_provider";
    }
    let relevant: Vec<&str> = considerations
        .iter()
        .filter(|c| {
            !matches!(
                c.reason.as_str(),
                "tier_mismatch" | "local_ram_unavailable" | "qwen4_offline" | "bonsai_offline" | "blind_review_same_provider"
            )
        })
        .map(|c| c.reason.as_str())
        .collect();
    if !relevant.is_empty() && relevant.iter().all(|r| *r == "session_review_reserve") {
        return "session_review_reserve";
    }
    if !relevant.is_empty() && relevant.iter().all(|r| *r == "hard_cap") {
        return "hard_cap";
    }
    if !relevant.is_empty()
        && relevant
            .iter()
            .all(|r| matches!(*r, "session_review_reserve" | "hard_cap"))
    {
        return "session_review_reserve";
    }
    if !relevant.is_empty()
        && relevant.iter().all(|r| {
            matches!(
                *r,
                "unknown_telemetry" | "stale_telemetry" | "demo_telemetry"
            )
        })
    {
        return "unknown_telemetry";
    }
    "no_eligible_provider"
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(super) fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-06T18:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    pub(super) fn healthy_meters(claude_5h: f64, codex_5h: f64, agy_5h: f64) -> Value {
        json!({
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "five_hour": { "pct": claude_5h },
                    "seven_day": { "pct": 35.0 }
                },
                "codex": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "five_hour": { "pct": codex_5h, "window_min": 300 },
                    "weekly": { "pct": 30.0, "window_min": 10080 }
                },
                "gemini": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "primary": { "pct": agy_5h, "window_min": 300 },
                    "secondary": { "pct": 25.0, "window_min": 10080 }
                }
            }
        })
    }

    #[test]
    fn quota_resets_use_dispatch_freshness_and_window_priority() {
        let now = now();
        let reset = now.timestamp() + 7200;
        let mut status = healthy_meters(100.0, 5.0, 5.0);
        status["meters"]["claude"]["five_hour"]["resets_at_epoch"] = json!(reset);
        for age in [240, -240] {
            status["meters"]["claude"]["age_min"] = json!(age);
            assert!(matches!(
                read_cloud_meter(&status, ProviderKind::Claude, now),
                MeterReading::Unusable("stale_telemetry")
            ));
            assert_eq!(schedule_quota_reset_ms(&status, "claude", now), None);
            assert_eq!(exhausted_reset_ms(&status, "claude", now), None);
        }

        let mut status = healthy_meters(15.0, 5.0, 5.0);
        for (key, minutes) in [
            ("primary", 30),
            ("primary", 300),
            ("weekly", 10080),
            ("secondary", 10080),
        ] {
            status["meters"]["claude"][key] =
                json!({"pct": 100, "window_min": minutes, "resets_at_epoch": reset});
            assert!(matches!(
                read_cloud_meter(&status, ProviderKind::Claude, now),
                MeterReading::Known { session: Some(s), weekly: Some(w), .. }
                    if s.pct == 15.0 && w.pct == 35.0
            ));
            assert_eq!(schedule_quota_reset_ms(&status, "claude", now), None);
            assert_eq!(exhausted_reset_ms(&status, "claude", now), None);
        }
        status["meters"]["claude"]["five_hour"] = json!({"reset_passed": true});
        assert_eq!(schedule_quota_reset_ms(&status, "claude", now), None);
    }

    #[test]
    fn quota_resets_keep_independent_evidence_and_latest_exhaustion() {
        let now = now();
        let session = now.timestamp() + 900;
        let weekly = now.timestamp() + 86400;
        let mut status = healthy_meters(5.0, 5.0, 100.0);
        status["meters"]["gemini"]["primary"]["resets_at_epoch"] = json!(session);
        status["meters"]["gemini"]["secondary"] = Value::Null;
        let check = |status: &Value, reset: i64| {
            let expected = Some(reset * 1000);
            assert_eq!(schedule_quota_reset_ms(status, "antigravity", now), expected);
            assert_eq!(exhausted_reset_ms(status, "antigravity", now), expected);
        };
        check(&status, session);
        status["meters"]["gemini"]["secondary"] =
            json!({"pct": 100, "window_min": 10080, "resets_at_epoch": weekly});
        check(&status, weekly);
        status["meters"]["gemini"]["primary"]["reset_invalid"] = json!(true);
        check(&status, weekly);

        // Wrong-duration generic slots alone are not quota evidence either.
        status["meters"]["gemini"]["primary"] =
            json!({"pct": 100, "window_min": 30, "resets_at_epoch": session});
        status["meters"]["gemini"]["secondary"]["window_min"] = json!(300);
        assert_eq!(schedule_quota_reset_ms(&status, "antigravity", now), None);
    }

    #[test]
    fn quota_resets_recognize_weekly_only_codex_primary_with_plan_evidence() {
        let now = now();
        let reset = now.timestamp() + 86400;
        let mut meter = codex_from_app_server(json!({
            "rateLimitsByLimitId": {"codex": {
                "limitId": "codex", "planType": "pro",
                "primary": {"windowDurationMins": 10080, "usedPercent": 100, "resetsAt": reset},
                "secondary": null
            }}
        }));
        assert_eq!(meter["five_hour_applicable"], false);
        // Keep just the original generic slot, without the normalized alias.
        meter["weekly"] = Value::Null;
        let mut status = json!({"meters": {"codex": meter}});
        assert!(matches!(
            read_cloud_meter(&status, ProviderKind::Codex, now),
            MeterReading::Known { session: None, weekly: Some(w), .. } if w.pct == 100.0
        ));
        assert_eq!(
            schedule_quota_reset_ms(&status, "codex", now),
            Some(reset * 1000)
        );
        status["meters"]["codex"]["plan_type"] = json!("unknown");
        assert_eq!(schedule_quota_reset_ms(&status, "codex", now), None);
    }

    #[test]
    fn reported_limit_requires_an_unambiguous_reset_and_only_holds_schedules() {
        let now = now();
        let reset = now.timestamp() + 900;
        let mut status = json!({"meters": {"codex": {
            "ok": true, "as_of": now.timestamp(), "limit_reached": "rate_limit_reached",
            "primary": {"pct": 80, "resets_at_epoch": reset}
        }}});
        assert_eq!(
            schedule_quota_reset_ms(&status, "codex", now),
            Some(reset * 1000)
        );
        assert_eq!(exhausted_reset_ms(&status, "codex", now), None);
        status["meters"]["codex"]["primary"]["window_min"] = json!(30);
        assert_eq!(schedule_quota_reset_ms(&status, "codex", now), None);
        status["meters"]["codex"]["primary"]["window_min"] = json!(300);
        status["meters"]["codex"]["secondary"] = json!({"pct": 10, "resets_at_epoch": reset + 60});
        assert_eq!(schedule_quota_reset_ms(&status, "codex", now), None);
        status["meters"]["codex"]["secondary"] = Value::Null;
        status["meters"]["codex"]["limit_reached"] = json!("workspace_limit_reached");
        assert_eq!(schedule_quota_reset_ms(&status, "codex", now), None);
    }

    pub(super) fn req(task_kind: TaskKind, risk_level: RiskLevel) -> DispatchEvalRequest {
        DispatchEvalRequest {
            task_kind,
            risk_level,
            scope_size: None,
            author_provider: None,
            touched_paths: None,
            touches_ml: None,
            prompt_context: None,
        }
    }

    #[test]
    fn pre_reset_burn_changes_dispatch_only_with_known_remaining_quota() {
        let request = req(TaskKind::Implementation, RiskLevel::Medium);
        let providers = json!({});
        let at = now();
        let deadline_s = (DEFAULT_PRE_RESET_BURN_WINDOW_MINS as f64 * SECONDS_PER_MINUTE) as i64;
        let at_s = at.timestamp();
        let window = |used| {
            let mut snapshot = healthy_meters(used, 10.0, 10.0);
            snapshot["meters"]["claude"]["five_hour"]["resets_at_epoch"] = json!(at_s + deadline_s);
            snapshot["meters"]["claude"]["seven_day"]["resets_at_epoch"] =
                json!(at_s + deadline_s + 1);
            snapshot
        };
        let inspect = |snapshot: &Value| {
            let decision = evaluate_at(&request, snapshot, &providers, None, at);
            let claude = decision
                .considered_providers
                .iter()
                .find(|row| row.provider == ProviderKind::Claude)
                .unwrap();
            let report = pre_reset_burn_status(snapshot, &providers, at);
            (
                decision.provider,
                claude.reason.clone(),
                report["providers"]["claude"]["pre_reset_burn_active"].clone(),
            )
        };

        let active = window(99.5);
        assert_eq!(
            inspect(&active),
            (Some(ProviderKind::Claude), "eligible".into(), json!(true))
        );
        let mut outside = window(90.0);
        outside["meters"]["claude"]["five_hour"]["resets_at_epoch"] = json!(at_s + deadline_s + 1);
        let (provider, reason, status) = inspect(&outside);
        assert_ne!(provider, Some(ProviderKind::Claude));
        assert_eq!(
            (reason.as_str(), status),
            ("session_review_reserve", json!(false))
        );

        let mut disabled = window(90.0);
        disabled["provider_pre_reset_burn_windows"] = json!({"claude": 0});
        let (_, reason, status) = inspect(&disabled);
        assert_eq!(
            (reason.as_str(), status),
            ("session_review_reserve", json!(false))
        );

        let mut missing = window(90.0);
        missing["meters"]["claude"]["five_hour"]["resets_at_epoch"] = Value::Null;
        let (_, reason, status) = inspect(&missing);
        assert_eq!(
            (reason.as_str(), status),
            ("session_review_reserve", Value::Null)
        );

        let mut conflicting_reset = window(90.0);
        conflicting_reset["meters"]["claude"]["five_hour"]["resets_at"] = json!(at_s + deadline_s + 2);
        let (_, reason, status) = inspect(&conflicting_reset);
        assert_eq!((reason.as_str(), status), ("session_review_reserve", Value::Null));

        let mut stale = window(90.0);
        stale["meters"]["claude"]["stale"] = json!(true);
        let (_, reason, status) = inspect(&stale);
        assert_eq!((reason.as_str(), status), ("stale_telemetry", Value::Null));

        let (_, reason, status) = inspect(&window(QUOTA_EXHAUSTED_PCT));
        assert_eq!((reason.as_str(), status), ("hard_cap", json!(false)));

        let mut held = window(90.0);
        held["provider_pacing_modes"] = json!({"anthropic": "hold"});
        let (_, reason, status) = inspect(&held);
        assert_eq!(
            (reason.as_str(), status),
            ("provider_pacing_hold", json!(false))
        );
    }

    #[test]
    fn declared_risk_markers_and_aliases_are_active_on_both_path_styles() {
        for marker in HIGH_RISK_PATH_MARKERS.into_iter().chain([
            "neon-merge", "gate-queue", "oauth2", "uninstall", "autoupdate",
        ]) {
            let windows = format!(r"SRC\{}\main.rs", marker.to_uppercase());
            assert!(is_high_risk_path(&windows), "{windows}");
            assert!(is_high_risk_path(&format!("src/{marker}.rs")), "{marker}");
        }
        assert!(!is_high_risk_path("gate/queue.rs"));
    }

    #[test]
    fn high_risk_path_auto_escalates_to_flagship_high() {
        let snap = healthy_meters(20.0, 40.0, 50.0);
        for path in [
            "rust/crates/fw-daemon/src/updater.rs",
            "desktop/src-tauri/src/updates.rs",
            "scripts/self_update.ps1",
            "src/release/publish.rs",
            "scripts/rollback.ps1",
            ".claude/hooks/pre_tool.py",
            "src/auth/bearer.rs",
            "scripts/worker-secrets.ps1",
            "scripts/install.ps1",
            "tools/install.py",
            "scripts/install_daemon.ps1",
            "src/installer/mod.rs",
            "C:\\Users\\example\\.claude\\c-watchdog\\neon_merge.py",
            "tools/gate_queue.py",
            "db/migrations/0042_add_users.sql",
            "deploy/cloudflare.toml",
        ] {
            let mut r = req(TaskKind::Fix, RiskLevel::Low);
            r.scope_size = Some(ScopeSize::Small);
            r.touched_paths = Some(vec![path.to_owned()]);

            let decision = evaluate_at(&r, &snap, &json!({}), None, now());
            assert!(decision.allowed, "path {path}");
            assert_eq!(decision.effective_risk, RiskLevel::High, "path {path}");
            assert!(decision.escalated_risk, "path {path}");
            assert_eq!(decision.effort, Some(EffortLevel::High), "path {path}");
            assert!(
                matches!(
                    decision.model.as_deref(),
                    Some("claude-opus-5-5" | "gpt-6.3-astra" | "gemini-4-neon")
                ),
                "unexpected model for {path}: {:?}",
                decision.model
            );
        }

        // Unrelated `author.rs`, `updated_at.rs`, and `installments.rs` must NOT falsely trigger markers.
        assert!(!is_high_risk_path("src/models/author.rs"));
        assert!(!is_high_risk_path("src/updated_at.rs"));
        assert!(!is_high_risk_path("src/billing/installments.rs"));

        let mut installments_req = req(TaskKind::Fix, RiskLevel::Low);
        installments_req.scope_size = Some(ScopeSize::Small);
        installments_req.touched_paths = Some(vec!["src/billing/installments.rs".to_owned()]);
        let installments_decision =
            evaluate_at(&installments_req, &snap, &json!({}), None, now());
        assert!(installments_decision.allowed);
        assert_eq!(installments_decision.effective_risk, RiskLevel::Low);
        assert!(!installments_decision.escalated_risk);
    }

    #[test]
    fn mechanical_small_fix_selects_lightweight_or_bonsai_instead_of_flagship() {
        // Without Bonsai online -> picks lightweight cloud model (lowest utilization).
        let snap = healthy_meters(45.0, 50.0, 15.0);
        let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
        r.scope_size = Some(ScopeSize::Small);
        let decision = evaluate_at(&r, &snap, &json!({}), None, now());
        assert!(decision.allowed);
        assert!(!decision.escalated_risk);
        assert_eq!(decision.provider, Some(ProviderKind::Antigravity));
        assert_eq!(decision.model.as_deref(), Some("gemini-4-hydrogen"));
        assert_eq!(decision.effort, Some(EffortLevel::Low));
        assert_eq!(
            decision.fallback,
            Some(FallbackRoute {
                provider: ProviderKind::Claude,
                model: "claude-haiku-5-5".to_owned(),
                effort: EffortLevel::Low,
            })
        );

        // Low-risk small fix with Codex having most headroom -> gpt-6-luna low.
        let snap_codex = healthy_meters(60.0, 10.0, 70.0);
        let mut fix_req = req(TaskKind::Fix, RiskLevel::Low);
        fix_req.scope_size = Some(ScopeSize::Small);
        let d_codex = evaluate_at(&fix_req, &snap_codex, &json!({}), None, now());
        assert!(d_codex.allowed);
        assert_eq!(d_codex.provider, Some(ProviderKind::Codex));
        assert_eq!(d_codex.model.as_deref(), Some("gpt-6-luna"));
        assert_eq!(d_codex.effort, Some(EffortLevel::Low));

        // With Bonsai online -> prefers unmetered local bonsai-2.5-27b with cloud fallback.
        let mut snap_bonsai = healthy_meters(45.0, 50.0, 15.0);
        snap_bonsai["meters"]["bonsai"] = json!({
            "ok": true,
            "stale": false,
            "online": true,
            "as_of": "2026-12-06T17:59:00Z"
        });
        let d_bonsai = evaluate_at(&r, &snap_bonsai, &json!({}), None, now());
        assert!(d_bonsai.allowed);
        assert_eq!(d_bonsai.provider, Some(ProviderKind::Bonsai));
        assert_eq!(d_bonsai.model.as_deref(), Some("bonsai-2.5-27b"));
        assert_eq!(d_bonsai.effort, Some(EffortLevel::Low));
        assert_eq!(
            d_bonsai.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Antigravity)
        );
    }

    #[test]
    fn medium_complexity_selects_midweight_models() {
        let snap = healthy_meters(20.0, 20.0, 20.0);
        let r = req(TaskKind::Implementation, RiskLevel::Medium);
        let d = evaluate_at(&r, &snap, &json!({}), None, now());
        assert!(d.allowed);
        assert_eq!(d.effort, Some(EffortLevel::Medium));
        assert!(matches!(
            d.model.as_deref(),
            Some("gemini-4-neon" | "gpt-6.2-sol" | "claude-sonnet-5-5")
        ));
    }

    #[test]
    fn five_hour_85_review_reserve_holds_non_review_and_allows_review() {
        let snap = healthy_meters(85.0, 91.0, 88.5);

        for non_review in [
            TaskKind::Implementation,
            TaskKind::Fix,
            TaskKind::Mechanical,
            TaskKind::Research,
        ] {
            let d = evaluate_at(
                &req(non_review, RiskLevel::Medium),
                &snap,
                &json!({}),
                None,
                now(),
            );
            assert!(!d.allowed, "{non_review:?} must be held at >= 85%");
            assert_eq!(d.reason, "session_review_reserve");
            assert!(d.provider.is_none());
            for c in &d.considered_providers {
                if c.provider.has_weekly_quota() {
                    assert!(!c.eligible);
                    assert_eq!(c.reason, "session_review_reserve");
                }
            }
        }

        // Review, blind_review, and verification are allowed up to 99%.
        for review_kind in [
            TaskKind::Review,
            TaskKind::BlindReview,
            TaskKind::Verification,
        ] {
            let mut r_review = req(review_kind, RiskLevel::Medium);
            if review_kind == TaskKind::BlindReview {
                r_review.author_provider = Some(ProviderKind::Antigravity);
            }
            let d = evaluate_at(&r_review, &snap, &json!({}), None, now());
            assert!(d.allowed, "{review_kind:?} must be allowed in 85..99%");
            assert_eq!(d.provider, Some(ProviderKind::Claude)); // 85% < 88.5% < 91%
        }

        // At 99% hard_cap, even blind_review is held.
        let capped = healthy_meters(99.0, 99.5, 100.0);
        let mut r_capped = req(TaskKind::BlindReview, RiskLevel::High);
        r_capped.author_provider = Some(ProviderKind::Codex);
        let d_capped = evaluate_at(&r_capped, &capped, &json!({}), None, now());
        assert!(!d_capped.allowed);
        assert_eq!(d_capped.reason, "hard_cap");
    }

    #[test]
    fn blind_review_never_recommends_author_provider() {
        // Author has the lowest utilization (5%), yet must be excluded.
        let snap = healthy_meters(5.0, 60.0, 70.0);
        let mut r = req(TaskKind::BlindReview, RiskLevel::Medium);
        r.author_provider = Some(ProviderKind::Claude);

        let d = evaluate_at(&r, &snap, &json!({}), None, now());
        assert!(d.allowed);
        assert_ne!(d.provider, Some(ProviderKind::Claude));
        assert_eq!(d.provider, Some(ProviderKind::Codex));
        assert_eq!(d.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(d.effort, Some(EffortLevel::Medium));
        assert_eq!(
            d.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Antigravity)
        );
        let claude = d
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Claude)
            .unwrap();
        assert!(!claude.eligible);
        assert_eq!(claude.reason, "blind_review_same_provider");

        // When only author_provider has live telemetry, fail closed instead of picking author.
        let solo = json!({
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "five_hour": { "pct": 10.0 },
                    "seven_day": { "pct": 10.0 }
                }
            }
        });
        let d_solo = evaluate_at(&r, &solo, &json!({}), None, now());
        assert!(!d_solo.allowed);
        assert!(d_solo.provider.is_none());
    }

    #[test]
    fn blind_review_holds_when_author_provider_omitted_or_null() {
        let snap = healthy_meters(5.0, 60.0, 70.0);

        for raw in [
            r#"{"task_kind":"blind_review","risk_level":"medium"}"#,
            r#"{"task_kind":"blind_review","risk_level":"medium","author_provider":null}"#,
        ] {
            let r: DispatchEvalRequest = serde_json::from_str(raw).unwrap();
            assert!(r.author_provider.is_none());
            let d = evaluate_at(&r, &snap, &json!({}), None, now());
            assert!(!d.allowed, "blind_review without author_provider must hold");
            assert_eq!(d.reason, "missing_author_provider");
            assert!(d.provider.is_none());
            assert!(d.fallback.is_none());
            assert!(
                d.considered_providers
                    .iter()
                    .all(|c| !c.eligible && c.reason == "missing_author_provider"),
                "all providers must be marked ineligible with missing_author_provider"
            );
        }

        // Same fixture with author_provider = "claude" -> Codex primary, Antigravity fallback, zero Claude routes.
        let r_claude: DispatchEvalRequest = serde_json::from_str(
            r#"{"task_kind":"blind_review","risk_level":"medium","author_provider":"claude"}"#,
        )
        .unwrap();
        let d_claude = evaluate_at(&r_claude, &snap, &json!({}), None, now());
        assert!(d_claude.allowed);
        assert_eq!(d_claude.provider, Some(ProviderKind::Codex));
        assert_eq!(
            d_claude.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Antigravity)
        );
        let claude = d_claude
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Claude)
            .unwrap();
        assert!(!claude.eligible);
        assert_eq!(claude.reason, "blind_review_same_provider");
    }

    #[test]
    fn ordinary_review_without_author_provider_routes_normally() {
        let snap = healthy_meters(5.0, 60.0, 70.0);
        let r: DispatchEvalRequest =
            serde_json::from_str(r#"{"task_kind":"review","risk_level":"medium"}"#).unwrap();
        assert!(r.author_provider.is_none());
        let d = evaluate_at(&r, &snap, &json!({}), None, now());
        assert!(d.allowed);
        assert_eq!(d.provider, Some(ProviderKind::Claude));
        assert_eq!(
            d.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Codex)
        );
    }

    #[test]
    fn unknown_stale_demo_telemetry_fails_closed_never_zero() {
        let cases = [
            ("empty snapshot", json!({})),
            (
                "ok false",
                json!({"meters": {"claude": {"ok": false, "five_hour": {"pct": 0.0}}}}),
            ),
            (
                "stale flag",
                json!({"meters": {"claude": {"ok": true, "stale": true, "five_hour": {"pct": 5.0}}}}),
            ),
            (
                "old as_of timestamp",
                json!({"meters": {"codex": {"ok": true, "stale": false, "as_of": "2026-12-06T17:00:00Z", "five_hour": {"pct": 5.0}}}}),
            ),
            (
                "future as_of timestamp",
                json!({"meters": {"codex": {"ok": true, "stale": false, "as_of": "2026-12-06T19:00:00Z", "five_hour": {"pct": 5.0}}}}),
            ),
            (
                "reset_passed window",
                json!({"meters": {"claude": {"ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z", "five_hour": {"pct": 5.0, "reset_passed": true}}}}),
            ),
            (
                "missing session pct",
                json!({"meters": {"claude": {"ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z", "seven_day": {"pct": 5.0}}}}),
            ),
            (
                "negative pct",
                json!({"meters": {"claude": {"ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z", "five_hour": {"pct": -1.0}}}}),
            ),
            (
                "demo snapshot",
                json!({"demo": true, "meters": {"claude": {"ok": true, "stale": false, "five_hour": {"pct": 1.0}}}}),
            ),
            (
                "demo meter source",
                json!({"meters": {"claude": {"ok": true, "stale": false, "source": "demo", "five_hour": {"pct": 1.0}}}}),
            ),
        ];

        for (label, snap) in cases {
            let d = evaluate_at(
                &req(TaskKind::Implementation, RiskLevel::Low),
                &snap,
                &json!({}),
                None,
                now(),
            );
            assert!(!d.allowed, "case '{label}' must fail closed");
            assert!(d.provider.is_none(), "case '{label}'");
        }
    }

    #[test]
    fn critical_host_ram_holds_dispatch_including_bonsai() {
        let mut snap = healthy_meters(10.0, 10.0, 10.0);
        snap["meters"]["bonsai"] = json!({"ok": true, "stale": false, "online": true});
        let critical = snapshot_from_bytes(1000, 80).unwrap(); // 92% used
        assert_eq!(critical.pressure, MemoryPressure::Critical);

        let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
        r.scope_size = Some(ScopeSize::Small);
        let d = evaluate_at(&r, &snap, &json!({}), Some(critical), now());
        assert!(!d.allowed);
        assert_eq!(d.reason, "host_ram_critical");
        assert!(
            d.considered_providers
                .iter()
                .all(|c| !c.eligible && c.reason == "host_ram_critical")
        );
    }

    #[test]
    fn gemini_4_carbon_is_never_recommended_for_any_input() {
        let snap = healthy_meters(95.0, 95.0, 5.0);
        for task_kind in [
            TaskKind::Review,
            TaskKind::BlindReview,
            TaskKind::Implementation,
            TaskKind::Fix,
            TaskKind::Mechanical,
            TaskKind::Research,
            TaskKind::Verification,
        ] {
            for risk_level in [RiskLevel::Low, RiskLevel::Medium, RiskLevel::High] {
                for scope in [ScopeSize::Small, ScopeSize::Medium, ScopeSize::Large] {
                    let r = DispatchEvalRequest {
                        task_kind,
                        risk_level,
                        scope_size: Some(scope),
                        author_provider: None,
                        touched_paths: None,
                        touches_ml: None,
                        prompt_context: None,
                    };
                    let d = evaluate_at(&r, &snap, &json!({}), None, now());
                    assert_ne!(d.model.as_deref(), Some("gemini-4-carbon"));
                    if let Some(fb) = &d.fallback {
                        assert_ne!(fb.model, "gemini-4-carbon");
                    }
                    for c in &d.considered_providers {
                        assert_ne!(c.model.as_deref(), Some("gemini-4-carbon"));
                    }
                }
            }
        }
    }

    #[test]
    fn expired_reset_timestamps_fail_closed_before_flattened_aliases() {
        let eval_now = now();
        let now_epoch = eval_now.timestamp();

        // 1. Claude five_hour expired by `resets_at` RFC3339 (without `reset_passed`)
        //    must NOT fall back to flattened `session_pct`.
        let claude_expired_5h = json!({
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "five_hour": { "pct": 10.0, "resets_at": "2026-12-06T17:59:59Z" },
                    "seven_day": { "pct": 20.0, "resets_at": "2026-12-10T00:00:00Z" },
                    "session_pct": 10.0,
                    "weekly_pct": 20.0
                }
            }
        });
        let d = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &claude_expired_5h,
            &json!({}),
            None,
            eval_now,
        );
        assert!(!d.allowed);
        let claude = d
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Claude)
            .unwrap();
        assert!(!claude.eligible);
        assert_eq!(claude.reason, "stale_telemetry");

        // 2. Gemini primary expired by `resets_at_epoch <= now_s` (as emitted by gemini.rs
        //    without `reset_passed`) must NOT fall back to flattened `session_pct`.
        let gemini_expired_primary = json!({
            "meters": {
                "gemini": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "primary": { "pct": 15.0, "window_min": 300, "resets_at_epoch": now_epoch },
                    "secondary": { "pct": 25.0, "window_min": 10080, "resets_at_epoch": now_epoch + 86400 },
                    "session_pct": 15.0,
                    "weekly_pct": 25.0
                }
            }
        });
        let d_gem = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &gemini_expired_primary,
            &json!({}),
            None,
            eval_now,
        );
        assert!(!d_gem.allowed);
        let agy = d_gem
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Antigravity)
            .unwrap();
        assert!(!agy.eligible);
        assert_eq!(agy.reason, "stale_telemetry");

        // 3. Expired weekly window (`seven_day` / `secondary`) must NOT fall back to
        //    flattened `weekly_pct` and must hold the provider.
        let expired_weekly = json!({
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "five_hour": { "pct": 10.0, "resets_at": "2026-12-06T22:00:00Z" },
                    "seven_day": { "pct": 20.0, "resets_at": "2026-12-06T17:59:00Z" },
                    "weekly_pct": 20.0
                }
            }
        });
        let d_week = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &expired_weekly,
            &json!({}),
            None,
            eval_now,
        );
        assert!(!d_week.allowed);
        let claude_w = d_week
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Claude)
            .unwrap();
        assert!(!claude_w.eligible);
        assert_eq!(claude_w.reason, "stale_telemetry");

        // 4. Future reset timestamps pass normally.
        let future_resets = json!({
            "meters": {
                "gemini": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "primary": { "pct": 15.0, "window_min": 300, "resets_at_epoch": now_epoch + 3600 },
                    "secondary": { "pct": 25.0, "window_min": 10080, "resets_at_epoch": now_epoch + 86400 }
                }
            }
        });
        let d_ok = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &future_resets,
            &json!({}),
            None,
            eval_now,
        );
        assert!(d_ok.allowed);
        assert_eq!(d_ok.provider, Some(ProviderKind::Antigravity));
    }

    #[test]
    fn missing_invalid_or_expired_weekly_window_holds_cloud_providers_not_bonsai() {
        let snap = json!({
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "five_hour": { "pct": 10.0 }
                },
                "codex": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "five_hour": { "pct": 10.0, "window_min": 300 },
                    "weekly": { "pct": -5.0 }
                },
                "gemini": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "primary": { "pct": 10.0, "window_min": 300 },
                    "secondary": { "pct": 20.0, "window_min": 300 }
                },
                "bonsai": {
                    "ok": true,
                    "stale": false,
                    "online": true,
                    "as_of": "2026-12-06T17:59:00Z"
                }
            }
        });

        // Medium implementation cannot use Bonsai -> all cloud providers fail closed.
        let d_cloud = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Medium),
            &snap,
            &json!({}),
            None,
            now(),
        );
        assert!(!d_cloud.allowed);
        for prov in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ] {
            let c = d_cloud
                .considered_providers
                .iter()
                .find(|c| c.provider == prov)
                .unwrap();
            assert!(!c.eligible, "{prov:?} must fail closed without valid weekly");
            assert_eq!(c.reason, "unknown_telemetry");
        }

        // Lightweight mechanical task can still use local Bonsai (no weekly quota).
        let mut r_mech = req(TaskKind::Mechanical, RiskLevel::Low);
        r_mech.scope_size = Some(ScopeSize::Small);
        let d_bonsai = evaluate_at(&r_mech, &snap, &json!({}), None, now());
        assert!(d_bonsai.allowed);
        assert_eq!(d_bonsai.provider, Some(ProviderKind::Bonsai));
        assert_eq!(d_bonsai.model.as_deref(), Some("bonsai-2.5-27b"));
        assert!(d_bonsai.fallback.is_none());
    }

    #[test]
    fn strict_as_of_freshness_and_generic_slot_window_min() {
        let eval_now = now();
        let fresh_epoch = eval_now.timestamp() - 60;
        let stale_epoch = eval_now.timestamp() - 3600;

        // Missing or non-string/non-number `as_of` must fail closed.
        for bad_as_of in [
            json!(null),
            json!(""),
            json!(true),
            json!({}),
            json!(stale_epoch),
        ] {
            let snap = json!({
                "meters": {
                    "claude": {
                        "ok": true,
                        "stale": false,
                        "as_of": bad_as_of,
                        "five_hour": { "pct": 10.0 },
                        "seven_day": { "pct": 20.0 }
                    }
                }
            });
            let d = evaluate_at(
                &req(TaskKind::Implementation, RiskLevel::Low),
                &snap,
                &json!({}),
                None,
                eval_now,
            );
            assert!(!d.allowed, "bad as_of {bad_as_of} must fail closed");
            let claude = d
                .considered_providers
                .iter()
                .find(|c| c.provider == ProviderKind::Claude)
                .unwrap();
            assert_eq!(claude.reason, "stale_telemetry");
        }

        // Documented numeric epoch `as_of` (e.g. raw `gemini_meter`) passes when fresh.
        let epoch_snap = json!({
            "gemini_meter": {
                "ok": true,
                "stale": false,
                "as_of": fresh_epoch,
                "primary": { "pct": 12.0, "window_min": 300 },
                "secondary": { "pct": 24.0, "window_min": 10080 }
            }
        });
        let d_epoch = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &epoch_snap,
            &json!({}),
            None,
            eval_now,
        );
        assert!(d_epoch.allowed);
        assert_eq!(d_epoch.provider, Some(ProviderKind::Antigravity));

        // Generic `primary` without `window_min: 300` or `secondary` without `window_min: 10080`
        // must NOT be treated as 5h / weekly windows.
        for bad_gemini in [
            json!({
                "ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z",
                "primary": { "pct": 10.0 },
                "secondary": { "pct": 20.0, "window_min": 10080 }
            }),
            json!({
                "ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z",
                "primary": { "pct": 10.0, "window_min": 60 },
                "secondary": { "pct": 20.0, "window_min": 10080 }
            }),
            json!({
                "ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z",
                "primary": { "pct": 10.0, "window_min": 300 },
                "secondary": { "pct": 20.0 }
            }),
        ] {
            let snap = json!({ "meters": { "gemini": bad_gemini } });
            let d = evaluate_at(
                &req(TaskKind::Implementation, RiskLevel::Low),
                &snap,
                &json!({}),
                None,
                eval_now,
            );
            assert!(!d.allowed, "generic slot without exact window_min must hold");
        }
    }

    #[test]
    fn live_host_ram_takes_precedence_over_embedded_status_ram() {
        let mut snap = healthy_meters(10.0, 10.0, 10.0);
        // Embedded status claims healthy 35% RAM, but live sample is Critical (94%).
        snap["host"] = json!({ "memory": { "used_percent": 35.0 } });
        let live_critical = snapshot_from_bytes(1000, 60).unwrap();
        assert_eq!(live_critical.pressure, MemoryPressure::Critical);

        let d_crit = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap,
            &json!({}),
            Some(live_critical),
            now(),
        );
        assert!(!d_crit.allowed);
        assert_eq!(d_crit.reason, "host_ram_critical");

        // Embedded status claims stale 95% RAM, but live sample is Normal (40%) -> live wins.
        snap["host"] = json!({ "memory": { "used_percent": 95.0 } });
        let live_normal = snapshot_from_bytes(1000, 600).unwrap();
        assert_eq!(live_normal.pressure, MemoryPressure::Normal);

        let d_ok = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap,
            &json!({}),
            Some(live_normal),
            now(),
        );
        assert!(d_ok.allowed);

        // When no live sample is supplied, embedded status RAM still applies.
        let d_fallback = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap,
            &json!({}),
            None,
            now(),
        );
        assert!(!d_fallback.allowed);
        assert_eq!(d_fallback.reason, "host_ram_critical");
    }

    #[test]
    fn reset_invalid_on_claude_meter_or_window_holds_fail_closed() {
        // 1. Meter-level `reset_invalid: true` as emitted by `meters::claude_meter`
        //    when `seven_day.resets_at` is malformed while retaining the percentage.
        let snap_meter_flag = json!({
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "reset_invalid": true,
                    "five_hour": { "pct": 15.0, "resets_at_epoch": 1796594400 },
                    "seven_day": { "pct": 25.0 }
                }
            }
        });
        let d_meter = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap_meter_flag,
            &json!({}),
            None,
            now(),
        );
        assert!(!d_meter.allowed);
        let claude_m = d_meter
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Claude)
            .unwrap();
        assert!(!claude_m.eligible);
        assert_eq!(claude_m.reason, "unknown_telemetry");

        // 2. Window-level `reset_invalid: true` on `seven_day`.
        let snap_window_flag = json!({
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "five_hour": { "pct": 15.0 },
                    "seven_day": { "pct": 25.0, "reset_invalid": true }
                }
            }
        });
        let d_win = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap_window_flag,
            &json!({}),
            None,
            now(),
        );
        assert!(!d_win.allowed);
        let claude_w = d_win
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Claude)
            .unwrap();
        assert!(!claude_w.eligible);
        assert_eq!(claude_w.reason, "unknown_telemetry");
    }

    #[test]
    fn primary_reset_invalid_without_window_min_fails_closed_before_flattened_fallback() {
        let snap = json!({
            "meters": {
                "gemini": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "primary": { "reset_invalid": true },
                    "session_pct": 10.0,
                    "secondary": { "pct": 25.0, "window_min": 10080 }
                }
            }
        });
        let d = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap,
            &json!({}),
            None,
            now(),
        );
        assert!(!d.allowed);
        assert_eq!(d.reason, "unknown_telemetry");
        let agy = d
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Antigravity)
            .unwrap();
        assert!(!agy.eligible);
        assert_eq!(agy.reason, "unknown_telemetry");
    }

    fn codex_from_app_server(reply: Value) -> Value {
        let zone = crate::clock::Zone::utc();
        let now_s = now().timestamp() as f64 - 120.0;
        crate::meters::codex_meter(&Ok(reply), &zone, now_s)
    }

    #[test]
    fn weekly_only_codex_pro_routes_on_weekly_util_and_respects_caps_and_holds() {
        let now_s = now().timestamp() as f64;
        let codex_low = codex_from_app_server(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "planType": "pro",
                    "primary": {
                        "windowDurationMins": 10080,
                        "usedPercent": 22.0,
                        "resetsAt": now_s + 86_400.0
                    },
                    "secondary": null
                }
            }
        }));
        assert_eq!(codex_low["five_hour_applicable"], false);

        // Claude at 30% 5h / 35% weekly vs weekly-only Codex Pro at 22% weekly -> Codex wins.
        let snap = json!({
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-06T17:58:00Z",
                    "five_hour": { "pct": 30.0 },
                    "seven_day": { "pct": 35.0 }
                },
                "codex": codex_low
            }
        });
        let d = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap,
            &json!({}),
            None,
            now(),
        );
        assert!(d.allowed);
        assert_eq!(d.provider, Some(ProviderKind::Codex));
        let codex_c = d
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Codex)
            .unwrap();
        assert!(codex_c.eligible);
        assert_eq!(codex_c.session_pct, None);
        assert_eq!(codex_c.weekly_pct, Some(22.0));

        // Higher weekly utilization (50%) ranks behind Claude (30%/35%) but stays eligible as fallback.
        let codex_higher = codex_from_app_server(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "planType": "pro",
                    "primary": {
                        "windowDurationMins": 10080,
                        "usedPercent": 50.0,
                        "resetsAt": now_s + 86_400.0
                    },
                    "secondary": null
                }
            }
        }));
        let snap_higher = json!({
            "meters": {
                "claude": snap["meters"]["claude"],
                "codex": codex_higher
            }
        });
        let d_higher = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap_higher,
            &json!({}),
            None,
            now(),
        );
        assert!(d_higher.allowed);
        assert_eq!(d_higher.provider, Some(ProviderKind::Claude));
        assert_eq!(
            d_higher.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Codex)
        );

        // At hard weekly cap (99%) -> ineligible.
        let codex_at_cap = codex_from_app_server(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "planType": "pro",
                    "primary": {
                        "windowDurationMins": 10080,
                        "usedPercent": 99.0,
                        "resetsAt": now_s + 86_400.0
                    },
                    "secondary": null
                }
            }
        }));
        let d_cap = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &json!({"meters": {"codex": codex_at_cap}}),
            &json!({}),
            None,
            now(),
        );
        assert!(!d_cap.allowed);
        let codex_cap_c = d_cap
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Codex)
            .unwrap();
        assert!(!codex_cap_c.eligible);
        assert_eq!(codex_cap_c.reason, "hard_cap");

        // Configured weekly cap (80%) also holds weekly-only Codex at 80%.
        let codex_80 = codex_from_app_server(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "planType": "pro",
                    "primary": {
                        "windowDurationMins": 10080,
                        "usedPercent": 80.0,
                        "resetsAt": now_s + 86_400.0
                    },
                    "secondary": null
                }
            }
        }));
        let d_cfg_cap = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &json!({"meters": {"codex": codex_80}}),
            &json!({"codex": {"caps": {"weekly_pct": 80.0}}}),
            None,
            now(),
        );
        assert!(!d_cfg_cap.allowed);
        let codex_cfg_cap_c = d_cfg_cap
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Codex)
            .unwrap();
        assert!(!codex_cfg_cap_c.eligible);
        assert_eq!(codex_cfg_cap_c.reason, "hard_cap");

        // Explicit provider hold via disabled provider -> ineligible.
        let d_disabled = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &json!({"meters": {"codex": snap["meters"]["codex"]}}),
            &json!({"codex": {"enabled": false}}),
            None,
            now(),
        );
        assert!(!d_disabled.allowed);
        let codex_dis_c = d_disabled
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Codex)
            .unwrap();
        assert!(!codex_dis_c.eligible);
        assert_eq!(codex_dis_c.reason, "provider_disabled");

        // Explicit provider hold via rateLimitReachedType -> ineligible.
        let codex_held = codex_from_app_server(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "planType": "pro",
                    "rateLimitReachedType": "codex",
                    "primary": {
                        "windowDurationMins": 10080,
                        "usedPercent": 20.0,
                        "resetsAt": now_s + 86_400.0
                    },
                    "secondary": null
                }
            }
        }));
        let d_held = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &json!({"meters": {"codex": codex_held}}),
            &json!({}),
            None,
            now(),
        );
        assert!(!d_held.allowed);
        let codex_held_c = d_held
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Codex)
            .unwrap();
        assert!(!codex_held_c.eligible);
        assert_eq!(codex_held_c.reason, "hard_cap");
    }

    #[test]
    fn weekly_only_codex_fails_closed_on_partial_unrecognized_stale_or_invalid_telemetry() {
        let now_s = now().timestamp() as f64;
        let future_reset = now_s + 86_400.0;

        let bad_cases = [
            // 1. Partial app-server response: missing `secondary` key.
            codex_from_app_server(json!({
                "rateLimitsByLimitId": {
                    "codex": {
                        "limitId": "codex",
                        "planType": "pro",
                        "primary": { "windowDurationMins": 10080, "usedPercent": 15.0, "resetsAt": future_reset }
                    }
                }
            })),
            // 2. Unrecognized / non-Pro plan.
            codex_from_app_server(json!({
                "rateLimitsByLimitId": {
                    "codex": {
                        "limitId": "codex",
                        "planType": "plus",
                        "primary": { "windowDurationMins": 10080, "usedPercent": 15.0, "resetsAt": future_reset },
                        "secondary": null
                    }
                }
            })),
            // 3. Missing planType.
            codex_from_app_server(json!({
                "rateLimitsByLimitId": {
                    "codex": {
                        "limitId": "codex",
                        "primary": { "windowDurationMins": 10080, "usedPercent": 15.0, "resetsAt": future_reset },
                        "secondary": null
                    }
                }
            })),
            // 4. Stale/expired weekly window (resetsAt in the past).
            codex_from_app_server(json!({
                "rateLimitsByLimitId": {
                    "codex": {
                        "limitId": "codex",
                        "planType": "pro",
                        "primary": { "windowDurationMins": 10080, "usedPercent": 15.0, "resetsAt": now_s - 60.0 },
                        "secondary": null
                    }
                }
            })),
            // 5. Invalid weekly percentage (> 100%).
            codex_from_app_server(json!({
                "rateLimitsByLimitId": {
                    "codex": {
                        "limitId": "codex",
                        "planType": "pro",
                        "primary": { "windowDurationMins": 10080, "usedPercent": 120.0, "resetsAt": future_reset },
                        "secondary": null
                    }
                }
            })),
            // 6. Direct snapshot missing `five_hour_applicable: false`.
            json!({
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "plan_type": "pro",
                "advertised_min": [10080],
                "weekly": { "pct": 15.0, "window_min": 10080, "resets_at_epoch": future_reset }
            }),
            // 7. Direct snapshot with invalid/non-weekly `window_min`.
            json!({
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "plan_type": "pro",
                "five_hour_applicable": false,
                "advertised_min": [10080],
                "weekly": { "pct": 15.0, "window_min": 2880, "resets_at_epoch": future_reset }
            }),
            // 8. Direct snapshot with stale `as_of`.
            json!({
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:00:00Z",
                "plan_type": "pro",
                "five_hour_applicable": false,
                "advertised_min": [10080],
                "weekly": { "pct": 15.0, "window_min": 10080, "resets_at_epoch": future_reset }
            }),
        ];

        for (idx, codex_meter) in bad_cases.into_iter().enumerate() {
            let d = evaluate_at(
                &req(TaskKind::Implementation, RiskLevel::Low),
                &json!({"meters": {"codex": codex_meter}}),
                &json!({}),
                None,
                now(),
            );
            assert!(!d.allowed, "case {idx} must fail closed");
            let codex_c = d
                .considered_providers
                .iter()
                .find(|c| c.provider == ProviderKind::Codex)
                .unwrap();
            assert!(!codex_c.eligible, "case {idx} must not mark codex eligible");
        }
    }

    #[test]
    fn bonsai_config_only_running_without_timestamp_fails_closed() {
        let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
        r.scope_size = Some(ScopeSize::Small);
        let snap = healthy_meters(45.0, 50.0, 15.0);
        let providers = json!({
            "bonsai": {
                "enabled": true,
                "running": true
            }
        });

        let d = evaluate_at(&r, &snap, &providers, None, now());
        assert!(d.allowed);
        assert_eq!(d.provider, Some(ProviderKind::Antigravity));
        assert_eq!(
            d.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Claude)
        );
        let bonsai = d
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Bonsai)
            .unwrap();
        assert!(!bonsai.eligible);
        assert_eq!(bonsai.reason, "stale_telemetry");

        let mut snap_top = healthy_meters(45.0, 50.0, 15.0);
        snap_top["bonsai"] = json!({ "running": true });
        let d_top = evaluate_at(&r, &snap_top, &json!({}), None, now());
        assert!(d_top.allowed);
        assert_ne!(d_top.provider, Some(ProviderKind::Bonsai));
        assert_ne!(
            d_top.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Bonsai)
        );
    }

    #[test]
    fn bonsai_expired_timestamp_reading_fails_closed() {
        let eval_now = now();
        let stale_epoch = eval_now.timestamp() - (DEFAULT_MAX_TELEMETRY_AGE_S as i64 + 60);
        let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
        r.scope_size = Some(ScopeSize::Small);

        let mut snap = healthy_meters(45.0, 50.0, 15.0);
        snap["meters"]["bonsai"] = json!({
            "ok": true,
            "online": true,
            "as_of": stale_epoch
        });
        let d = evaluate_at(&r, &snap, &json!({}), None, eval_now);
        assert!(d.allowed);
        assert_ne!(d.provider, Some(ProviderKind::Bonsai));
        assert_ne!(
            d.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Bonsai)
        );
        let bonsai = d
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Bonsai)
            .unwrap();
        assert!(!bonsai.eligible);
        assert_eq!(bonsai.reason, "stale_telemetry");

        let snap_cloud = healthy_meters(45.0, 50.0, 15.0);
        let stale_providers = json!({
            "bonsai": {
                "running": true,
                "healthy": true,
                "as_of": stale_epoch
            }
        });
        let d_prov = evaluate_at(&r, &snap_cloud, &stale_providers, None, eval_now);
        assert!(d_prov.allowed);
        assert_ne!(d_prov.provider, Some(ProviderKind::Bonsai));
        assert_ne!(
            d_prov.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Bonsai)
        );
    }

    #[test]
    fn bonsai_unhealthy_timestamp_reading_fails_closed() {
        let eval_now = now();
        let fresh_epoch = eval_now.timestamp() - 30;
        let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
        r.scope_size = Some(ScopeSize::Small);

        let mut snap = healthy_meters(45.0, 50.0, 15.0);
        snap["meters"]["bonsai"] = json!({
            "ok": true,
            "healthy": false,
            "as_of": fresh_epoch
        });
        let d = evaluate_at(&r, &snap, &json!({}), None, eval_now);
        assert!(d.allowed);
        assert_ne!(d.provider, Some(ProviderKind::Bonsai));
        assert_ne!(
            d.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Bonsai)
        );
        let bonsai = d
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Bonsai)
            .unwrap();
        assert!(!bonsai.eligible);
        assert_eq!(bonsai.reason, "bonsai_offline");

        let snap_cloud = healthy_meters(45.0, 50.0, 15.0);
        let unhealthy_providers = json!({
            "bonsai": {
                "running": true,
                "healthy": false,
                "as_of": fresh_epoch
            }
        });
        let d_prov = evaluate_at(&r, &snap_cloud, &unhealthy_providers, None, eval_now);
        assert!(d_prov.allowed);
        assert_ne!(d_prov.provider, Some(ProviderKind::Bonsai));
        assert_ne!(
            d_prov.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Bonsai)
        );
    }

    #[test]
    fn bonsai_fresh_healthy_timestamp_reading_is_eligible_primary() {
        let eval_now = now();
        let fresh_epoch = eval_now.timestamp() - 30;
        let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
        r.scope_size = Some(ScopeSize::Small);

        let mut snap = healthy_meters(45.0, 50.0, 15.0);
        snap["meters"]["bonsai"] = json!({
            "ok": true,
            "online": true,
            "as_of": fresh_epoch
        });
        let d = evaluate_at(&r, &snap, &json!({}), None, eval_now);
        assert!(d.allowed);
        assert_eq!(d.provider, Some(ProviderKind::Bonsai));
        assert_eq!(d.model.as_deref(), Some("bonsai-2.5-27b"));
        assert_eq!(d.effort, Some(EffortLevel::Low));
        assert_eq!(
            d.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Antigravity)
        );

        let snap_cloud = healthy_meters(45.0, 50.0, 15.0);
        let healthy_providers = json!({
            "bonsai": {
                "running": true,
                "healthy": true,
                "as_of": fresh_epoch
            }
        });
        let d_prov = evaluate_at(&r, &snap_cloud, &healthy_providers, None, eval_now);
        assert!(d_prov.allowed);
        assert_eq!(d_prov.provider, Some(ProviderKind::Bonsai));
        assert_eq!(d_prov.model.as_deref(), Some("bonsai-2.5-27b"));
        assert_eq!(d_prov.effort, Some(EffortLevel::Low));
        assert_eq!(
            d_prov.fallback.as_ref().map(|f| f.provider),
            Some(ProviderKind::Antigravity)
        );
    }
}
