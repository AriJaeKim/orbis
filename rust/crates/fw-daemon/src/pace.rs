//! Pace projection: the derived `status.json` fields of the Python daemon
//! (`usage_daemon.status_of` over `usage_watch.snapshot`), calibrated on the live
//! Claude meter observation instead of hand-recorded readings.
//!
//! Every value that cannot be derived stays `null`; nothing unknown is reported as 0.
use crate::{
    clock::{DAY_ABBR, Zone, weekday_of},
    ledger::{self, History, Reading as LedgerReading},
    storage::load_skill_config,
};
use serde_json::{Map, Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Length of a session window, seconds (`usage_watch.WIN`).
pub(crate) const WINDOW_S: f64 = 5.0 * 3600.0;
/// Length of the weekly window, seconds.
pub(crate) const WEEK_S: f64 = 7.0 * 86_400.0;
/// How far a meter observation may sit outside the window it names (`usage_ledger.SLACK`).
const SLACK_S: f64 = 120.0;
/// Session percent at which no new workflow may start (`usage_watch.HOLD_AT`).
pub(crate) const HOLD_AT: f64 = 99.0;
/// Weekly or session percent at which running work must stop (`usage_watch.STOP_AT`).
pub(crate) const STOP_AT: f64 = 99.0;
/// A weekly percent under this is too coarse to calibrate on (`usage_ledger.CAL_MIN_PCT`).
const CAL_MIN_PCT: f64 = 3.0;
/// Weekly percent minus elapsed gap threshold (percentage points) for under-pace advice.
const UNDER_PACE_GAP_PTS: f64 = 10.0;
/// Default discrepancy threshold (percentage points) for flagging shadow drift when
/// weekly pace borrows prior-week calibration.
pub(crate) const PRIOR_WEEK_DRIFT_THRESHOLD_PTS: f64 = 5.0;
const DEFAULT_WINDOW_BUDGET_M: f64 = 47.7;
const CONFIG_BUDGET_SRC: &str = "config window_budget_m";
const ALL_DAYS: [u8; 7] = [0, 1, 2, 3, 4, 5, 6];

/// The config.json keys the projection reads, with the ledger's defaults.
#[derive(Clone, Debug)]
pub(crate) struct Config {
    pub zone: Zone,
    pub reset_weekday: u8,
    pub reset_hour: u8,
    /// Sorted weekdays (0 = Monday) that count toward the even-pace ceiling.
    pub work_days: Vec<u8>,
    /// Session window size in weighted tokens when no meter reading sizes it.
    pub window_budget: f64,
    /// True when `window_budget_m` is the user's own value, not the shipped default.
    pub budget_set: bool,
    pub window_min_reading_pct: f64,
    /// Follow the weekly reset the live meter reports instead of the configured one.
    pub auto_reset: bool,
    /// Keep live rate limits while skipping transcript-derived pace accounting.
    pub limits_only: bool,
    /// Live meter sources to read (`meters`), in order.
    pub meters: Vec<String>,
    pub meter_max_age_min: f64,
    pub gemini_expected_account: Option<String>,
    pub meter_record: bool,
    pub meter_poll_every: Option<Duration>,
    pub claude_bin: Option<PathBuf>,
    /// Emit shadow-only prior-week calibration provenance and drift diagnostics.
    pub prior_week_drift_shadow_enabled: bool,
    /// Discrepancy threshold (percentage points) for flagging prior-week calibration drift.
    pub prior_week_drift_threshold_pts: f64,
}

fn opt_in(value: &Value) -> bool {
    match value {
        Value::Bool(value) => *value,
        Value::String(text) => matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Value::Number(num) => num.as_f64().is_some_and(|v| v != 0.0 && v.is_finite()),
        _ => false,
    }
}

fn enabled(value: &Value) -> bool {
    match value {
        Value::Bool(value) => *value,
        Value::String(text) => !matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off" | "none" | "null"
        ),
        other => other.as_f64() != Some(0.0),
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

fn whole(v: &Value, lo: f64, hi: f64) -> Option<u8> {
    number(v)
        .filter(|n| (lo..=hi).contains(n) && n.fract() == 0.0)
        .map(|n| n as u8)
}

/// A `work_days` value as sorted weekdays; `None` unless it is a non-empty list of
/// different whole numbers from 0 to 6 (`usage_ledger.parse_work_days`).
fn parse_work_days(v: &Value) -> Option<Vec<u8>> {
    let list = v.as_array().filter(|a| !a.is_empty())?;
    let mut out = Vec::with_capacity(list.len());
    for day in list {
        let day = whole(day, 0.0, 6.0)?;
        if out.contains(&day) {
            return None;
        }
        out.push(day);
    }
    out.sort_unstable();
    Some(out)
}

impl Default for Config {
    fn default() -> Self {
        Self::from_value(&Value::Null)
    }
}

impl Config {
    /// Read the keys from a parsed config.json; a missing or unusable value falls
    /// back to its default, as in the Python ledger.
    pub(crate) fn from_value(config: &Value) -> Self {
        let budget =
            number(&config["window_budget_m"]).filter(|n| *n > 0.0 && (n * 1e6).is_finite());
        let meters = match config["meters"].as_array() {
            Some(list) => list
                .iter()
                .filter_map(|m| m.as_str())
                .filter(|m| matches!(*m, "claude" | "codex" | "gemini"))
                .fold(Vec::new(), |mut acc: Vec<String>, m| {
                    if !acc.iter().any(|seen| seen == m) {
                        acc.push(m.to_owned());
                    }
                    acc
                }),
            None => vec!["claude".to_owned(), "codex".to_owned()],
        };
        let meter_poll_every =
            (config["meter_poll"] == true && meters.iter().any(|m| m == "claude")).then(|| {
                number(&config["meter_poll_min"])
                    .and_then(|n| Duration::try_from_secs_f64(n.max(1.0) * 60.0).ok())
                    .unwrap_or(Duration::from_secs(600))
            });
        Self {
            meter_poll_every,
            claude_bin: config["claude_bin"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            zone: Zone::configured(config["timezone"].as_str()),
            reset_weekday: whole(&config["reset_weekday"], 0.0, 6.0).unwrap_or(4),
            reset_hour: whole(&config["reset_hour"], 0.0, 23.0).unwrap_or(14),
            work_days: parse_work_days(&config["work_days"]).unwrap_or_else(|| ALL_DAYS.to_vec()),
            window_budget: budget.unwrap_or(DEFAULT_WINDOW_BUDGET_M) * 1e6,
            budget_set: budget.is_some_and(|n| n != DEFAULT_WINDOW_BUDGET_M),
            window_min_reading_pct: number(&config["window_min_reading_pct"])
                .filter(|n| (0.0..=100.0).contains(n))
                .unwrap_or(10.0),
            auto_reset: enabled(&config["auto_reset"]),
            limits_only: config["limits_only"].as_bool().unwrap_or_default(),
            meters,
            meter_max_age_min: number(&config["meter_max_age_min"])
                .filter(|n| *n >= 0.0)
                .unwrap_or(30.0),
            gemini_expected_account: config["gemini_expected_account"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            meter_record: config["meter_record"].is_null() || enabled(&config["meter_record"]),
            prior_week_drift_shadow_enabled: opt_in(&config["prior_week_drift_shadow_enabled"]),
            prior_week_drift_threshold_pts: number(&config["prior_week_drift_threshold_pts"])
                .filter(|n| (0.0..=100.0).contains(n))
                .unwrap_or(PRIOR_WEEK_DRIFT_THRESHOLD_PTS),
        }
    }

    /// Load `<skill_dir>/config.json`; a missing or unreadable file gives the defaults.
    pub(crate) fn load(skill_dir: Option<&Path>) -> Self {
        let config = skill_dir
            .filter(|p| !p.as_os_str().is_empty())
            .map(load_skill_config)
            .unwrap_or_default();
        Self::from_value(&config)
    }

    fn all_days(&self) -> bool {
        self.work_days == ALL_DAYS
    }
}

/// One rate-limit window as the meter reported it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Window {
    /// Used percent, 0..=100; `None` when absent or out of range.
    pub pct: Option<f64>,
    /// Unix seconds the window ends; `None` when absent or unusable.
    pub reset: Option<f64>,
}

/// A live Claude meter observation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Reading {
    /// Unix seconds the meter was observed.
    pub seen: f64,
    pub five_hour: Window,
    pub seven_day: Window,
}

impl Reading {
    pub(crate) fn as_ledger(&self, zone: &Zone, now: f64, count_start: f64) -> LedgerReading {
        let weekly = if self.seen >= count_start {
            current_pct(&self.seven_day, self.seen, now, WEEK_S)
        } else {
            None
        };
        let session = current_pct(&self.five_hour, self.seen, now, WINDOW_S);
        let mut text = zone.iso(self.seen).unwrap_or_default();
        if let Some(pct) = weekly {
            text.push_str(&format!(",{}", fmt_g(round_to(pct, 1))));
            if let Some(pct) = session {
                text.push_str(&format!(",{}", fmt_g(round_to(pct, 1))));
            }
        }
        LedgerReading {
            at: self.seen,
            weekly,
            session,
            text,
        }
    }
}

/// Accepted reset times and the observations that established them.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ResetTimes {
    pub five_hour: Option<(f64, f64)>,
    pub seven_day: Option<(f64, f64)>,
}

impl ResetTimes {
    pub(crate) fn from_reading(reading: Option<&Reading>, now: f64) -> Self {
        let Some(reading) = reading else {
            return Self::default();
        };
        let seen = reading.seen;
        Self {
            five_hour: placed(reading.five_hour.reset, seen, WINDOW_S).map(|end| (end, seen)),
            seven_day: placed(reading.seven_day.reset, seen, WEEK_S)
                .filter(|_| (0.0..=WEEK_S).contains(&(now - seen)))
                .map(|end| (end, seen)),
        }
    }
}

/// Python `round(x, places)`: the exact binary value rounded to decimal, ties to even.
fn round_to(x: f64, places: usize) -> f64 {
    let rounded: f64 = format!("{x:.places$}").parse().unwrap_or(x);
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn round1(x: f64) -> Value {
    json!(round_to(x, 1))
}

/// Weighted tokens as `1,234.5M` (`usage_ledger.M`).
fn fmt_m(x: f64) -> String {
    let s = format!("{:.1}", x / 1e6);
    let (sign, body) = match s.strip_prefix('-') {
        Some(body) => ("-", body),
        None => ("", s.as_str()),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, "0"));
    let mut grouped = String::with_capacity(int.len() + int.len() / 3);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    format!("{sign}{grouped}.{frac}M")
}

/// Python `%g` for a percent: six significant digits, trailing zeros dropped.
pub(crate) fn fmt_g(x: f64) -> String {
    if x == 0.0 || !x.is_finite() {
        return "0".to_owned();
    }
    let exp = x.abs().log10().floor() as i32;
    let decimals = (5 - exp).clamp(0, 12) as usize;
    let s = format!("{x:.decimals$}");
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        s
    }
}

/// `work days Mon-Fri` style: a run of 3 or more days (it may wrap past Sunday)
/// as First-Last, others by name (`usage_ledger.work_days_label`).
fn work_days_label(days: &[u8]) -> String {
    let on = |d: u8| days.contains(&(d % 7));
    if ALL_DAYS.iter().all(|d| on(*d)) {
        return "work days every day".to_owned();
    }
    let mut parts = Vec::new();
    for d in ALL_DAYS {
        if on(d) && !on(d + 6) {
            let mut run = vec![d];
            while on(run[run.len() - 1] + 1) {
                run.push((run[run.len() - 1] + 1) % 7);
            }
            let name = |x: &u8| DAY_ABBR[usize::from(*x)];
            parts.push(if run.len() >= 3 {
                format!("{}-{}", name(&run[0]), name(&run[run.len() - 1]))
            } else {
                run.iter().map(name).collect::<Vec<_>>().join(", ")
            });
        }
    }
    format!("work days {}", parts.join(", "))
}

/// Real seconds of `[a, b)` on the given local weekdays, each day running from
/// local midnight to the next (`usage_ledger.work_seconds`).
fn work_seconds(zone: &Zone, a: f64, b: f64, days: &[u8]) -> Option<f64> {
    if b < a {
        return work_seconds(zone, b, a, days).map(|s| -s);
    }
    let day = zone.local(a)?.days;
    let mut total = 0.0;
    // A week is 8 local days at most; the bound only stops a broken calendar.
    for day in std::iter::successors(Some(day), |day| Some(day + 1)).take(800) {
        let start = zone.at(day, 0)?;
        let end = zone.at(day + 1, 0)?;
        if days.contains(&weekday_of(day)) {
            total += (end.min(b) - start.max(a)).max(0.0);
        }
        if end >= b {
            return Some(total);
        }
    }
    None
}

/// The share of `[start, end)` elapsed at `now`, counting work days only
/// (`usage_ledger.work_fraction`). A span with no work time counts as fully elapsed.
fn work_fraction(cfg: &Config, start: f64, now: f64, end: f64) -> Option<f64> {
    // Calendar resets can be 167 or 169 hours apart. Count actual seconds
    // between the resolved instants, including both occurrences of a folded hour.
    let seconds = |until| {
        if cfg.all_days() {
            Some(until - start)
        } else {
            work_seconds(&cfg.zone, start, until, &cfg.work_days)
        }
    };
    let total = seconds(end)?;
    Some(if total > 0.0 { seconds(now)? / total } else { 1.0 })
}

/// `(start, end)` of the configured week holding `now`: the latest `reset_weekday`
/// at `reset_hour` local that is not after `now`, and the same wall time 7 days on.
fn config_week(cfg: &Config, now: f64) -> Option<(f64, f64)> {
    let today = cfg.zone.local(now)?;
    let back = (i64::from(today.weekday) - i64::from(cfg.reset_weekday)).rem_euclid(7);
    let mut day = today.days - back;
    if cfg.zone.at(day, cfg.reset_hour)? > now {
        day -= 7;
    }
    Some((
        cfg.zone.at(day, cfg.reset_hour)?,
        cfg.zone.at(day + 7, cfg.reset_hour)?,
    ))
}

/// The week immediately preceding the current one, with the same reset rule.
pub(crate) fn previous_week(cfg: &Config, start: f64, resets: ResetTimes) -> Option<f64> {
    if cfg.auto_reset && resets.seven_day.is_some() {
        Some(start - WEEK_S)
    } else {
        config_week(cfg, start - 1.0).map(|(start, _)| start)
    }
}

/// OK, HOLD or STOP (`usage_watch.level`); `None` when the weekly percent is unknown
/// and no known percent already forces a stop.
pub(crate) fn level(weekly: Option<f64>, session: Option<f64>) -> Option<&'static str> {
    if weekly.is_some_and(|p| p >= STOP_AT) || session.is_some_and(|p| p >= STOP_AT) {
        return Some("STOP");
    }
    weekly?;
    Some(if session.is_some_and(|p| p >= HOLD_AT) {
        "HOLD"
    } else {
        "OK"
    })
}

/// What the ledger knows about the current 5-hour session window.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Session {
    Unknown,
    Closed,
    Open {
        start: f64,
        end: f64,
        source: Option<&'static str>,
    },
}

fn total(spend: Option<&[(f64, f64)]>, lo: f64, hi: f64) -> Option<f64> {
    let spend = spend?;
    let first = spend.partition_point(|(at, _)| *at < lo);
    let sum = spend[first..]
        .iter()
        .take_while(|(at, _)| *at < hi)
        .map(|(_, weighted)| weighted)
        .sum::<f64>();
    sum.is_finite().then_some(sum)
}

fn placed(reset: Option<f64>, seen: f64, span: f64) -> Option<f64> {
    reset.filter(|end| end - span - SLACK_S <= seen && seen <= end + SLACK_S)
}

pub(crate) fn week(cfg: &Config, now: f64, resets: ResetTimes) -> Option<(f64, f64, &'static str)> {
    if cfg.auto_reset
        && let Some((end, _)) = resets.seven_day
    {
        let k = ((now - end) / WEEK_S).floor() + 1.0;
        return Some((end + (k - 1.0) * WEEK_S, end + k * WEEK_S, "meter"));
    }
    config_week(cfg, now).map(|(start, end)| (start, end, "config"))
}

fn current_pct(window: &Window, seen: f64, now: f64, span: f64) -> Option<f64> {
    // A value without a reset may describe a current meter observation, but cannot
    // establish the window or calibrate a budget.
    window.pct.filter(|_| {
        window.reset.is_none_or(|end| fw_core::pacing::observation_in_window(seen, now, end, span))
    })
}

/// Provenance of the weekly token-to-percent calibration slope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WeeklyCalibrationSource {
    /// Calibrated from a reading in the current reset window.
    CurrentWeek,
    /// Borrowed from a reading in the immediately preceding reset window.
    PriorWeek,
}

impl WeeklyCalibrationSource {
    pub(crate) const fn is_prior_week(self) -> bool {
        matches!(self, Self::PriorWeek)
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::CurrentWeek => "current_week",
            Self::PriorWeek => "prior_week",
        }
    }
}

/// Optional account identifiers used to refuse cross-account shadow drift comparisons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DriftAccountScope<'a> {
    pub calibration_account: Option<&'a str>,
    pub meter_account: Option<&'a str>,
}

/// Shadow-only diagnostic comparing a prior-week-calibrated weekly projection against
/// a fresh, verified same-account, same-reset-window provider meter reading.
///
/// Shadow-only: never alters pacing levels, `weekly_pct`, or dispatch decisions.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PriorWeekDriftDiagnostic {
    pub threshold_pts: f64,
    pub prior_week_calibration: bool,
    pub calibration_source: Option<WeeklyCalibrationSource>,
    pub account_verified: bool,
    pub compared: bool,
    pub drift_flagged: bool,
    pub skip_reason: Option<&'static str>,
    pub projected_pct: Option<f64>,
    pub fresh_meter_pct: Option<f64>,
    pub discrepancy_pts: Option<f64>,
    pub projected_action: Option<&'static str>,
    pub meter_action: Option<&'static str>,
    pub action_differs: Option<bool>,
}

impl PriorWeekDriftDiagnostic {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "threshold_pts": self.threshold_pts,
            "prior_week_calibration": self.prior_week_calibration,
            "calibration_source": self.calibration_source.map(WeeklyCalibrationSource::as_str),
            "account_verified": self.account_verified,
            "compared": self.compared,
            "drift_flagged": self.drift_flagged,
            "skip_reason": self.skip_reason,
            "projected_pct": self.projected_pct,
            "fresh_meter_pct": self.fresh_meter_pct,
            "discrepancy_pts": self.discrepancy_pts,
            "projected_action": self.projected_action,
            "meter_action": self.meter_action,
            "action_differs": self.action_differs,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccountScopeCheck {
    VerifiedMatch,
    DifferentAccount,
    UnverifiedAccount,
}

fn check_account_scope(scope: DriftAccountScope<'_>) -> AccountScopeCheck {
    match (
        scope
            .calibration_account
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        scope
            .meter_account
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        (Some(cal), Some(meter)) => {
            if cal.eq_ignore_ascii_case(meter) {
                AccountScopeCheck::VerifiedMatch
            } else {
                AccountScopeCheck::DifferentAccount
            }
        }
        _ => AccountScopeCheck::UnverifiedAccount,
    }
}

/// Suggested weekly pacing action derived from `pace.rs` thresholds.
fn suggested_pacing_action(
    weekly_pct: f64,
    elapsed_pct: Option<f64>,
    session_pct: Option<f64>,
) -> Option<&'static str> {
    if !weekly_pct.is_finite() {
        return None;
    }
    if weekly_pct >= STOP_AT || session_pct.is_some_and(|p| p >= STOP_AT) {
        return Some("stop");
    }
    if session_pct.is_some_and(|p| p >= HOLD_AT) {
        return Some("hold");
    }
    let elapsed = elapsed_pct.filter(|e| e.is_finite())?;
    let gap = elapsed - weekly_pct;
    if gap < 0.0 {
        Some("slow_down")
    } else if gap > UNDER_PACE_GAP_PTS {
        Some("under_pace")
    } else {
        Some("on_pace")
    }
}

/// Evaluate shadow drift between a prior-week-calibrated weekly projection and a fresh,
/// verified same-account, same-reset-window provider meter reading.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_prior_week_drift(
    cfg: &Config,
    calibration_source: Option<WeeklyCalibrationSource>,
    projected_week: Option<f64>,
    elapsed_pct: Option<f64>,
    session_pct: Option<f64>,
    week: Option<(f64, f64, &'static str)>,
    count_start: f64,
    meter: Option<&Reading>,
    now: f64,
    account_scope: DriftAccountScope<'_>,
) -> PriorWeekDriftDiagnostic {
    let threshold_pts = if cfg.prior_week_drift_threshold_pts.is_finite()
        && (0.0..=100.0).contains(&cfg.prior_week_drift_threshold_pts)
    {
        cfg.prior_week_drift_threshold_pts
    } else {
        PRIOR_WEEK_DRIFT_THRESHOLD_PTS
    };
    let account_check = check_account_scope(account_scope);
    let account_verified = matches!(account_check, AccountScopeCheck::VerifiedMatch);
    let prior_week_calibration =
        calibration_source.is_some_and(WeeklyCalibrationSource::is_prior_week);
    let skip = |reason: &'static str| PriorWeekDriftDiagnostic {
        threshold_pts,
        prior_week_calibration,
        calibration_source,
        account_verified,
        compared: false,
        drift_flagged: false,
        skip_reason: Some(reason),
        projected_pct: projected_week
            .filter(|_| prior_week_calibration)
            .filter(|p| p.is_finite())
            .map(|p| round_to(p, 1)),
        fresh_meter_pct: None,
        discrepancy_pts: None,
        projected_action: None,
        meter_action: None,
        action_differs: None,
    };

    if !cfg.prior_week_drift_shadow_enabled {
        return skip("shadow_disabled");
    }
    if !prior_week_calibration {
        return skip("not_prior_week_calibration");
    }
    let Some(projected_pct) = projected_week.filter(|p| p.is_finite()) else {
        return skip("no_weekly_projection");
    };
    let Some((start, end, _)) = week else {
        return skip("missing_week");
    };
    let Some(reading) = meter else {
        return skip("missing_meter");
    };
    match account_check {
        AccountScopeCheck::VerifiedMatch => {}
        AccountScopeCheck::DifferentAccount => return skip("different_account"),
        AccountScopeCheck::UnverifiedAccount => return skip("unverified_account"),
    }
    if !now.is_finite()
        || !reading.seen.is_finite()
        || !cfg.meter_max_age_min.is_finite()
        || cfg.meter_max_age_min < 0.0
        || reading.seen > now
        || (now - reading.seen) > cfg.meter_max_age_min * 60.0
    {
        return skip("stale_meter");
    }
    if reading.seen < start || reading.seen < count_start {
        return skip("cross_reset_boundary");
    }
    let Some(meter_reset) = reading.seven_day.reset.filter(|r| r.is_finite()) else {
        return skip("missing_meter_reset");
    };
    if meter_reset <= now
        || meter_reset - WEEK_S > now
        || placed(Some(meter_reset), reading.seen, WEEK_S).is_none()
        || (meter_reset - end).abs() > SLACK_S
    {
        return skip("cross_reset_boundary");
    }
    let Some(fresh_meter_pct) = reading
        .seven_day
        .pct
        .filter(|p| p.is_finite() && (0.0..=100.0).contains(p))
    else {
        return skip("missing_meter_pct");
    };

    let raw_diff = (projected_pct - fresh_meter_pct).abs();
    let drift_flagged = raw_diff >= threshold_pts;
    let projected_action = suggested_pacing_action(projected_pct, elapsed_pct, session_pct);
    let meter_action = suggested_pacing_action(fresh_meter_pct, elapsed_pct, session_pct);
    let action_differs = projected_action.zip(meter_action).map(|(a, b)| a != b);

    PriorWeekDriftDiagnostic {
        threshold_pts,
        prior_week_calibration,
        calibration_source,
        account_verified,
        compared: true,
        drift_flagged,
        skip_reason: None,
        projected_pct: Some(round_to(projected_pct, 1)),
        fresh_meter_pct: Some(round_to(fresh_meter_pct, 1)),
        discrepancy_pts: Some(round_to(raw_diff, 1)),
        projected_action,
        meter_action,
        action_differs,
    }
}

/// Project the recorded ledger and the latest meter observation. A stale meter
/// can still place a reset, but its percentages are cleared by the caller.
pub(crate) fn project_status(
    cfg: &Config,
    meter: Option<&Reading>,
    resets: ResetTimes,
    now: f64,
    spend: Option<(f64, &[(f64, f64)])>,
    history: &History,
) -> Map<String, Value> {
    project_status_scoped(
        cfg,
        meter,
        resets,
        now,
        spend,
        history,
        DriftAccountScope::default(),
    )
}

pub(crate) fn project_status_scoped(
    cfg: &Config,
    meter: Option<&Reading>,
    resets: ResetTimes,
    now: f64,
    spend: Option<(f64, &[(f64, f64)])>,
    history: &History,
    account_scope: DriftAccountScope<'_>,
) -> Map<String, Value> {
    let covered_from = spend.map_or(f64::INFINITY, |(cutoff, _)| cutoff);
    let spend = spend.map(|(_, events)| events);
    let zone = &cfg.zone;
    let week = week(cfg, now, resets);
    let start = week.map_or(now, |(start, _, _)| start);
    let count_start = history.count_start(start, now);
    let elapsed = week
        .and_then(|(_, end, _)| work_fraction(cfg, count_start, now, end))
        .map(|share| share * 100.0);

    let live_reading = meter
        .filter(|r| r.seen <= now)
        .map(|r| r.as_ledger(zone, now, count_start));
    let direct_session = || live_reading.as_ref().and_then(|r| Some((r.at, r.session?)));
    let current = history
        .readings
        .iter()
        .filter(|r| r.at >= start)
        .chain(live_reading.iter().filter(|_| cfg.meter_record))
        .filter(|r| r.weekly.is_some_and(|p| p > 0.0))
        .max_by(|a, b| a.at.total_cmp(&b.at));
    let current = current.and_then(|reading| {
        if count_start > start && reading.at >= count_start && reading.weekly? < CAL_MIN_PCT {
            history
                .readings
                .iter()
                .rev()
                .find(|r| start <= r.at && r.at < count_start)
                .or(Some(reading))
        } else {
            Some(reading)
        }
    });
    let calibrate = |reading: &LedgerReading, since: f64| {
        let from = history.count_start(since, reading.at);
        if from < covered_from {
            return None;
        }
        let per_pct = total(spend, from, reading.at)? / reading.weekly?;
        (per_pct.is_finite() && per_pct > 0.0 && (100.0 * per_pct).is_finite()).then_some(per_pct)
    };
    let prior_start = previous_week(cfg, start, resets);
    let previous = if current.is_none_or(|r| r.weekly.is_some_and(|p| p < CAL_MIN_PCT)) {
        prior_start.and_then(|previous| {
            let reading = history.readings.iter().rev().find(|r| {
                previous <= r.at && r.at < start && r.weekly.is_some_and(|p| p >= CAL_MIN_PCT)
            })?;
            Some((
                reading,
                calibrate(reading, previous)?,
                WeeklyCalibrationSource::PriorWeek,
            ))
        })
    } else {
        None
    };
    let calibration = previous.or_else(|| {
        let reading = current?;
        Some((
            reading,
            calibrate(reading, start)?,
            WeeklyCalibrationSource::CurrentWeek,
        ))
    });
    let spent_week = total(spend, count_start, now);
    let projected_week = calibration
        .zip(spent_week)
        .and_then(|((_, per_pct, _), spent)| {
            let pct = spent / per_pct;
            pct.is_finite().then_some(pct)
        });
    let calibration_source = projected_week.and(calibration).map(|(_, _, src)| src);
    let weekly_pct = projected_week.or_else(|| live_reading.as_ref()?.weekly);
    let left = calibration
        .zip(spent_week)
        .map(|((_, per_pct, _), spent)| 100.0 * per_pct - spent);

    // Reconstruct sessions across the weekly boundary. Starting at the first
    // message of the new week would move an already open window forward.
    let since = prior_start.unwrap_or(start - WINDOW_S);
    let ends = history.ends(since, resets.five_hour.filter(|_| cfg.auto_reset));
    let resets = &history.resets[history.resets.partition_point(|at| *at < since)..];
    let events = spend.unwrap_or_default();
    let events = &events[events.partition_point(|(at, _)| *at < since)..];
    let window_at = |at| {
        let times = events.iter().map(|&(t, _)| t).take_while(|t| *t < at);
        ledger::window_start(times, resets, &ends, at)
    };
    let session = match window_at(now).filter(|win| now < win + WINDOW_S) {
        Some(start) => {
            let end = start + WINDOW_S;
            let source = ends
                .iter()
                .find(|known| known.at == end)
                .map(|known| known.source);
            Session::Open { start, end, source }
        }
        None if spend.is_some() => Session::Closed,
        None => Session::Unknown,
    };
    let readings_since = match session {
        Session::Open { start: opened, .. } => start.min(opened),
        _ => start,
    };
    let session_readings = || {
        history
            .readings
            .iter()
            .filter(|r| r.at >= readings_since)
            .filter_map(|r| r.session.map(|pct| (r.at, pct)))
    };
    let newest = |a: &(f64, f64), b: &(f64, f64)| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1));
    let mut candidates: Vec<_> = session_readings()
        .chain(direct_session().filter(|_| cfg.meter_record))
        .filter(|(_, pct)| *pct > 0.0 && *pct >= cfg.window_min_reading_pct)
        .collect();
    candidates.sort_by(newest);
    let session_cal = candidates.into_iter().rev().find_map(|(at, pct)| {
        let win = window_at(at).filter(|win| at < win + WINDOW_S)?;
        let from = history.count_start(win, at);
        if from < covered_from {
            return None;
        }
        let before = total(spend, from, at)?;
        let budget = before / pct * 100.0;
        (budget.is_finite() && budget > 0.0).then_some((at, budget))
    });

    let mut budget = cfg.window_budget;
    let mut budget_src = CONFIG_BUDGET_SRC.to_owned();
    let mut sized = false;
    let mut session_spent = None;
    let mut session_read = None;
    let mut session_pct = None;
    let mut window_elapsed = None;
    if let Some((at, from_reading)) = session_cal {
        budget = from_reading;
        if let Some(label) = zone.day_hm(at) {
            budget_src = format!("reading {label}");
        }
    }
    if let Session::Open { start, end, .. } = session {
        let since = history.count_start(start, now);
        if since >= covered_from {
            session_spent = total(spend, since, now);
        }
        window_elapsed = Some((now - start) / (end - start) * 100.0);
        let here = session_cal.filter(|(at, _)| *at >= since);
        if let Some((at, _)) = here {
            if let Some(label) = zone.hm(at) {
                budget_src = format!("reading {label}");
            }
        } else if cfg.budget_set {
            budget = cfg.window_budget;
            budget_src = CONFIG_BUDGET_SRC.to_owned();
        }
        session_read = session_readings()
            .chain(direct_session())
            .filter(|(at, _)| since <= *at)
            .max_by(newest);
        if here.is_some() || cfg.budget_set {
            session_pct = session_spent
                .map(|spent| spent / budget * 100.0)
                .filter(|p| p.is_finite());
        }
        // A configured budget or rounding can underestimate a measured stop.
        // In that case report the reading without promising projected headroom.
        let measured_stop = session_read.is_some_and(|(_, pct)| pct >= STOP_AT);
        sized = session_pct.is_some_and(|p| !measured_stop || p >= STOP_AT);
        if !sized {
            session_pct = session_read.map(|(_, pct)| pct);
        }
    } else if session == Session::Unknown {
        // A current percentage can exist even when no reset was advertised.
        session_pct = live_reading.as_ref().and_then(|r| r.session);
    }
    let session_left = match session {
        Session::Open { .. } if sized => session_spent.map(|spent| budget - spent),
        Session::Closed => Some(budget),
        _ => None,
    };
    let level = level(weekly_pct, session_pct);
    let (window_label, window_end, window_src) = match session {
        Session::Open { start, end, source } => {
            let end = zone.hm(end);
            let label = zone
                .hm(start)
                .zip(end.as_ref())
                .map(|(a, b)| format!("{a}-{b}"));
            (label, end, source)
        }
        _ => (None, None, None),
    };
    let known = match window_src {
        Some("meter") => " (end from the meter)",
        Some("recorded") => " (end recorded)",
        _ => "",
    };

    // ---- the one-line summary (`usage_watch.pace_line` and `advice`) ----
    let window_text = match session {
        Session::Unknown => "session (5h) unknown (no session window from the meter)".to_owned(),
        Session::Closed => format!(
            "session (5h) no open window (next message opens one; full = {})",
            fmt_m(budget)
        ),
        Session::Open { .. } => {
            let span = window_label.as_deref().unwrap_or("?");
            let gone = window_elapsed.map_or_else(|| "?".to_owned(), |pct| format!("{pct:.0}%"));
            match (sized, session_pct, session_left) {
                (true, Some(pct), Some(left)) => format!(
                    "session (5h) {span}{known} ~{pct:.0}% of {} ({budget_src}; \
                     window {gone} elapsed) left {}",
                    fmt_m(budget),
                    fmt_m(left)
                ),
                _ => {
                    let got = match session_read
                        .and_then(|(at, pct)| zone.hm(at).map(|label| (pct, label)))
                    {
                        Some((pct, at)) => format!(
                            "{}% at {at} (the last reading, as read: no reading sizes this \
                             window yet",
                            fmt_g(pct)
                        ),
                        _ => "not calibrated (no session reading in this window yet".to_owned(),
                    };
                    let spent = session_spent
                        .map(|spent| format!(" spent {}", fmt_m(spent)))
                        .unwrap_or_default();
                    format!(
                        "session (5h) {span}{known} {got}; window {gone} \
                         elapsed){spent}"
                    )
                }
            }
        }
    };
    let full_windows = match (left, session) {
        (Some(left), Session::Closed) => Some(left / budget),
        (Some(left), Session::Open { .. }) if sized => Some(left / budget),
        _ => None,
    };
    let mark = if cfg.all_days() {
        String::new()
    } else {
        format!(", {}", work_days_label(&cfg.work_days))
    };
    let ceiling = elapsed
        .map(|e| format!("even-pace ceiling {e:.1}%{mark}"))
        .unwrap_or_else(|| "even-pace ceiling unknown".to_owned());
    let previous = if calibration.is_some_and(|(_, _, src)| src.is_prior_week()) {
        " (budget from last week's reading)"
    } else {
        ""
    };
    let mut weekly_text = match weekly_pct {
        Some(pct) => format!("weekly ~{pct:.1}%{previous} ({ceiling})"),
        None => format!("weekly unknown (no current weekly meter reading; {ceiling})"),
    };
    if let Some(left) = left {
        weekly_text.push_str(&format!(" left {}", fmt_m(left)));
        if let Some(n) = full_windows {
            weekly_text.push_str(&format!(" = {n:.1} full windows"));
        }
    }
    let reset_text = match week.and_then(|(_, end, src)| zone.day_hm(end).map(|at| (at, src))) {
        Some((at, "meter")) => format!("reset {at} (from the meter)"),
        Some((at, _)) => format!("reset {at}"),
        None => "reset unknown".to_owned(),
    };

    let end_text = window_end.as_deref().unwrap_or("the window ends");
    let session_advice = match level {
        Some("STOP") if weekly_pct.is_some_and(|p| p >= STOP_AT) => format!(
            "weekly at {STOP_AT}%+: TaskStop every workflow now and launch nothing before the reset"
        ),
        Some("STOP") => format!(
            "session at {STOP_AT}%+: TaskStop running workflows now (resume them from cache \
             after {end_text}); launch nothing; agents die at 100%"
        ),
        Some("HOLD") => format!(
            "session at {HOLD_AT}%+: launch no new workflow before {end_text}; let running ones \
             finish"
        ),
        _ => match session {
            Session::Unknown => "session unknown".to_owned(),
            Session::Open { .. } if !sized && session_pct.is_none() => {
                "session not calibrated".to_owned()
            }
            _ => "session has room".to_owned(),
        },
    };
    let mut weekly_advice = match (weekly_pct, elapsed) {
        (Some(pct), Some(elapsed)) => {
            let gap = elapsed - pct;
            let by = gap.abs();
            if gap < 0.0 {
                format!(
                    "weekly OVER even pace by {by:.1} pts: slow down, 100% before the reset is \
                     a failure"
                )
            } else if gap > UNDER_PACE_GAP_PTS {
                format!(
                    "weekly UNDER pace by {by:.1} pts: room to spend more across the windows left"
                )
            } else {
                format!("weekly on pace (under by {by:.1} pts)")
            }
        }
        _ => "weekly pace unknown".to_owned(),
    };
    if let (Some(left), Some(room)) = (left, session_left)
        && sized
        && matches!(session, Session::Open { .. })
        && left < room
    {
        weekly_advice.push_str(&format!(
            "; the WEEKLY limit runs out before this session window does: stop at {} more",
            fmt_m(left)
        ));
    }
    let pace_line = zone.day_hm(now).map(|at| {
        format!(
            "USAGE PACE {at} | {weekly_text}, {reset_text} | {window_text} | {}: \
             {session_advice}; {weekly_advice}",
            level.unwrap_or("UNKNOWN")
        )
    });

    let reading_text = calibration.map(|(r, _, _)| r.text.as_str()).or_else(|| {
        live_reading
            .as_ref()
            .filter(|r| r.weekly.is_some())
            .map(|r| r.text.as_str())
    });

    let mut out = Map::new();
    out.insert("weekly_pct".into(), weekly_pct.map_or(Value::Null, round1));
    if cfg.prior_week_drift_shadow_enabled {
        let drift = evaluate_prior_week_drift(
            cfg,
            calibration_source,
            projected_week,
            elapsed,
            session_pct,
            week,
            count_start,
            meter,
            now,
            account_scope,
        );
        out.insert(
            "prior_week_calibration".into(),
            json!(drift.prior_week_calibration),
        );
        out.insert(
            "weekly_calibration_src".into(),
            json!(calibration_source.map(WeeklyCalibrationSource::as_str)),
        );
        out.insert("prior_week_drift".into(), drift.to_json());
    }
    out.insert(
        "weekly_left_m".into(),
        left.map_or(Value::Null, |n| round1(n / 1e6)),
    );
    out.insert(
        "weekly_elapsed_pct".into(),
        elapsed.map_or(Value::Null, round1),
    );
    out.insert(
        "session_pct".into(),
        session_pct.map_or(Value::Null, round1),
    );
    out.insert("session_window".into(), json!(window_label));
    out.insert("session_window_src".into(), json!(window_src));
    out.insert(
        "session_left_m".into(),
        session_left.map_or(Value::Null, |n| round1(n / 1e6)),
    );
    out.insert("session_budget_m".into(), round1(budget / 1e6));
    out.insert("session_budget_src".into(), json!(budget_src));
    out.insert(
        "reset".into(),
        json!(week.and_then(|(_, end, _)| zone.iso(end))),
    );
    out.insert("reset_src".into(), json!(week.map(|(_, _, src)| src)));
    out.insert("reading".into(), json!(reading_text));
    out.insert("level".into(), json!(level));
    out.insert("pace_line".into(), json!(pace_line));
    if !cfg.all_days() {
        out.insert("work_days".into(), json!(cfg.work_days));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-04T22:00:00Z: Friday 14:00 in Los Angeles (PST).
    const FRI_14: f64 = 1_796_421_600.0;
    const HOUR: f64 = 3600.0;
    const DAY: f64 = 86_400.0;

    fn project(
        cfg: &Config,
        reading: &Reading,
        now: f64,
        spend: Option<&[(f64, f64)]>,
    ) -> Map<String, Value> {
        project_status(
            cfg,
            Some(reading),
            ResetTimes::from_reading(Some(reading), now),
            now,
            spend.map(|events| (0.0, events)),
            &History::default(),
        )
    }

    fn window(pct: f64, reset: f64) -> Window {
        Window {
            pct: Some(pct),
            reset: Some(reset),
        }
    }

    /// Wednesday 10:00 local, mid-week between two Friday 14:00 resets.
    fn midweek() -> (f64, Reading) {
        let now = FRI_14 + 4.0 * DAY + 20.0 * HOUR;
        let reading = Reading {
            seen: now - 600.0,
            five_hour: window(40.0, now + 3.0 * HOUR),
            seven_day: window(62.0, FRI_14 + 7.0 * DAY),
        };
        (now, reading)
    }

    #[test]
    fn config_defaults_match_the_ledger_and_bad_values_fall_back() {
        let cfg = Config::from_value(&Value::Null);
        assert_eq!((cfg.reset_weekday, cfg.reset_hour), (4, 14));
        assert_eq!(cfg.work_days, ALL_DAYS);
        assert_eq!(cfg.window_budget, 47.7e6);
        assert!(!cfg.budget_set && cfg.auto_reset);
        assert_eq!(cfg.window_min_reading_pct, 10.0);
        assert_eq!(cfg.meters, ["claude", "codex"]);
        assert_eq!(cfg.meter_max_age_min, 30.0);
        assert!(!cfg.prior_week_drift_shadow_enabled);
        assert_eq!(cfg.prior_week_drift_threshold_pts, 5.0);

        let cfg = Config::from_value(&json!({
            "timezone": "UTC", "reset_weekday": 2.0, "reset_hour": 9, "work_days": [4, 0, 1, 2, 3],
            "window_budget_m": 60, "window_min_reading_pct": 25, "auto_reset": false,
            "meters": ["codex", "codex", "gemini", 7], "meter_max_age_min": 5,
            "prior_week_drift_shadow_enabled": true, "prior_week_drift_threshold_pts": 7.5,
        }));
        assert_eq!((cfg.reset_weekday, cfg.reset_hour), (2, 9));
        assert_eq!(cfg.work_days, [0, 1, 2, 3, 4]);
        assert_eq!(cfg.window_budget, 60e6);
        assert!(cfg.budget_set && !cfg.auto_reset);
        assert_eq!(cfg.window_min_reading_pct, 25.0);
        assert_eq!(cfg.meters, ["codex", "gemini"]);
        assert_eq!(cfg.meter_max_age_min, 5.0);
        assert!(cfg.prior_week_drift_shadow_enabled);
        assert_eq!(cfg.prior_week_drift_threshold_pts, 7.5);
        assert_eq!(cfg.zone.iso(FRI_14).unwrap(), "2026-12-04T22:00:00+00:00");

        let bad = Config::from_value(&json!({
            "timezone": "Not/AZone", "reset_weekday": 7, "reset_hour": 1.5, "work_days": [1, 1],
            "window_budget_m": -3, "window_min_reading_pct": "x", "auto_reset": "no",
            "meters": "claude", "meter_max_age_min": -1,
            "prior_week_drift_shadow_enabled": "bogus", "prior_week_drift_threshold_pts": -1,
        }));
        assert_eq!((bad.reset_weekday, bad.reset_hour), (4, 14));
        assert_eq!(bad.work_days, ALL_DAYS);
        assert_eq!(bad.window_budget, 47.7e6);
        assert!(!bad.budget_set && !bad.auto_reset);
        assert_eq!(bad.meters, ["claude", "codex"]);
        assert_eq!(bad.meter_max_age_min, 30.0);
        assert!(!bad.prior_week_drift_shadow_enabled);
        assert_eq!(bad.prior_week_drift_threshold_pts, 5.0);
        assert_eq!(
            Config::from_value(&json!({"prior_week_drift_threshold_pts": 101.0}))
                .prior_week_drift_threshold_pts,
            5.0
        );
        // The shipped default is not the user's own setting.
        assert!(!Config::from_value(&json!({"window_budget_m": 47.7})).budget_set);
        for days in [
            json!([]),
            json!([7]),
            json!([true]),
            json!([1.5]),
            json!("1"),
            json!([0, 0]),
        ] {
            assert!(parse_work_days(&days).is_none(), "{days}");
        }
    }

    #[test]
    fn number_formats_match_python() {
        assert_eq!(fmt_m(47.7e6), "47.7M");
        assert_eq!(fmt_m(1_234_560_000.0), "1,234.6M");
        assert_eq!(fmt_m(1_234_567_890_000.0), "1,234,567.9M");
        assert_eq!(fmt_m(0.0), "0.0M");
        assert_eq!(fmt_m(-2_500_000.0), "-2.5M");
        assert_eq!(fmt_g(67.0), "67");
        assert_eq!(fmt_g(12.5), "12.5");
        assert_eq!(fmt_g(100.0), "100");
        assert_eq!(fmt_g(0.25), "0.25");
        assert_eq!(fmt_g(0.0), "0");
        assert_eq!(fmt_g(33.333_333_333), "33.3333");
        assert_eq!(round_to(2.55, 1), 2.5); // binary 2.55 is just under the tie
        assert_eq!(round_to(0.25, 1), 0.2); // an exact tie goes to even
        assert_eq!(round_to(-0.04, 1).to_string(), "0");
    }

    #[test]
    fn work_day_labels_group_runs() {
        assert_eq!(work_days_label(&[0, 1, 2, 3, 4]), "work days Mon-Fri");
        assert_eq!(
            work_days_label(&[0, 1, 2, 3, 4, 5, 6]),
            "work days every day"
        );
        assert_eq!(work_days_label(&[0, 2, 4]), "work days Mon, Wed, Fri");
        assert_eq!(work_days_label(&[0, 1, 5, 6]), "work days Sat-Tue");
        assert_eq!(work_days_label(&[0, 1, 3]), "work days Mon, Tue, Thu");
    }

    #[test]
    fn level_stops_at_the_limit_and_stays_unknown_without_a_weekly_reading() {
        assert_eq!(level(Some(62.0), Some(40.0)), Some("OK"));
        assert_eq!(level(Some(62.0), None), Some("OK"));
        assert_eq!(level(Some(0.0), Some(0.0)), Some("OK"));
        assert_eq!(level(Some(99.0), Some(1.0)), Some("STOP"));
        assert_eq!(level(Some(10.0), Some(99.5)), Some("STOP"));
        assert_eq!(level(Some(98.9), Some(98.9)), Some("OK"));
        // No weekly reading: unknown, never OK; a session at the limit still stops.
        assert_eq!(level(None, Some(40.0)), None);
        assert_eq!(level(None, None), None);
        assert_eq!(level(None, Some(100.0)), Some("STOP"));
    }

    #[test]
    fn config_week_runs_between_reset_wall_times() {
        let cfg = Config::default();
        // Friday 14:00 exactly opens a new week.
        assert_eq!(
            config_week(&cfg, FRI_14).unwrap(),
            (FRI_14, FRI_14 + 7.0 * DAY)
        );
        assert_eq!(
            config_week(&cfg, FRI_14 - 1.0).unwrap(),
            (FRI_14 - 7.0 * DAY, FRI_14)
        );
        assert_eq!(
            config_week(&cfg, FRI_14 + 6.9 * DAY).unwrap(),
            (FRI_14, FRI_14 + 7.0 * DAY)
        );
        // Across the spring clock change the week is an hour short in real time.
        let march = FRI_14 + 98.0 * DAY; // Friday 2027-03-12 14:00 PST; clocks change on the 14th
        let (start, end) = config_week(&cfg, march + DAY).unwrap();
        assert_eq!(start, march);
        assert_eq!(end - start, 7.0 * DAY - HOUR);
    }

    #[test]
    fn spring_forward_and_fall_back_weeks_use_their_epoch_duration() {
        let cfg = Config::default();
        for (friday, hours) in [
            ("2026-03-06T14:00:00-08:00", 167.0),
            ("2026-10-30T14:00:00-07:00", 169.0),
        ] {
            let start = cfg.zone.parse(friday).unwrap();
            let midpoint = start + hours * HOUR / 2.0;
            let status = project_status(
                &cfg, None, ResetTimes::default(), midpoint, None, &History::default(),
            );
            assert_eq!(status["weekly_elapsed_pct"], 50.0, "{friday}");

            // A provider's rolling seven-day window still lasts exactly 168 hours.
            let now = start + WEEK_S / 2.0;
            let meter = Reading {
                seen: now,
                seven_day: window(40.0, start + WEEK_S),
                five_hour: Window::default(),
            };
            let status = project(&cfg, &meter, now, None);
            assert_eq!(status["reset_src"], "meter");
            assert_eq!(status["weekly_elapsed_pct"], 50.0, "{friday}");
        }
    }

    #[test]
    fn session_elapsed_crosses_the_spring_gap_and_autumn_fold() {
        let cfg = Config::default();
        for (opened, current, expected) in [
            ("2026-03-08T00:30:00-08:00", "2026-03-08T06:00:00-07:00", "window 90% elapsed"),
            ("2026-11-01T01:50:00-07:00", "2026-11-01T01:10:00-08:00", "window 7% elapsed"),
        ] {
            let start = cfg.zone.parse(opened).unwrap();
            let now = cfg.zone.parse(current).unwrap();
            let meter = Reading {
                seen: now,
                five_hour: window(20.0, start + WINDOW_S),
                seven_day: Window::default(),
            };
            let status = project(&cfg, &meter, now, None);
            let line = status["pace_line"].as_str().unwrap();
            assert!(line.contains(expected), "{line}");
        }
    }

    #[test]
    fn full_projection_from_a_meter_reading_and_token_ledger() {
        let cfg = Config::default();
        let (now, reading) = midweek();
        let week_start = FRI_14;
        let window_start = now - 2.0 * HOUR;
        // 124M weighted before the observation this week, 20M of it in the open window;
        // 1M more after the observation.
        let spend = [
            (week_start - 10.0, 500e6), // last week: not counted
            (week_start + DAY, 104e6),
            (window_start + 60.0, 20e6),
            (now - 60.0, 1e6),
        ];
        let s = project(&cfg, &reading, now, Some(&spend));
        assert_eq!(s["weekly_pct"], 62.5);
        assert_eq!(s["session_pct"], 42.0);
        // 4 days 20 hours of 7 days.
        assert_eq!(s["weekly_elapsed_pct"], 69.0);
        // 124M is 62%: 2M per percent, 200M in all, 125M spent by now.
        assert_eq!(s["weekly_left_m"], 75.0);
        assert_eq!(s["reset"], "2026-12-11T14:00:00-08:00");
        assert_eq!(s["reset_src"], "meter");
        assert_eq!(s["session_window"], "08:00-13:00");
        assert_eq!(s["session_window_src"], "meter");
        // 20M is 40% of the window: 50M in all, 21M spent by now.
        assert_eq!(s["session_budget_m"], 50.0);
        assert_eq!(s["session_budget_src"], "reading 09:50");
        assert_eq!(s["session_left_m"], 29.0);
        assert_eq!(s["level"], "OK");
        assert_eq!(s["reading"], "2026-12-09T09:50:00-08:00,62,40");
        assert!(s.get("work_days").is_none());
        assert_eq!(
            s["pace_line"],
            "USAGE PACE Wed 10:00 | weekly ~62.5% (even-pace ceiling 69.0%) left 75.0M = 1.5 full \
             windows, reset Fri 14:00 (from the meter) | session (5h) 08:00-13:00 (end from the \
             meter) ~42% of 50.0M (reading 09:50; window 40% elapsed) left 29.0M | OK: session \
             has room; weekly on pace (under by 6.5 pts)"
        );
    }

    #[test]
    fn without_a_token_ledger_the_token_fields_stay_null() {
        let cfg = Config::default();
        let (now, reading) = midweek();
        let s = project(&cfg, &reading, now, None);
        assert_eq!(s["weekly_pct"], 62.0);
        assert_eq!(s["weekly_elapsed_pct"], 69.0);
        assert!(s["weekly_left_m"].is_null());
        assert!(s["session_left_m"].is_null());
        // The configured window size is a setting, not a measurement.
        assert_eq!(s["session_budget_m"], 47.7);
        assert_eq!(s["session_budget_src"], "config window_budget_m");
        assert_eq!(s["session_window"], "08:00-13:00");
        assert_eq!(s["level"], "OK");
        assert_eq!(
            s["pace_line"],
            "USAGE PACE Wed 10:00 | weekly ~62.0% (even-pace ceiling 69.0%), reset Fri 14:00 (from \
             the meter) | session (5h) 08:00-13:00 (end from the meter) 40% at 09:50 (the last \
             reading, as read: no reading sizes this window yet; window 40% elapsed) | OK: \
             session has room; weekly on pace (under by 7.0 pts)"
        );
        // An empty ledger is known spend of nothing: still no basis to calibrate on.
        let s = project(&cfg, &reading, now, Some(&[]));
        assert!(s["weekly_left_m"].is_null());
        assert!(s["session_left_m"].is_null());
    }

    #[test]
    fn a_small_weekly_reading_can_calibrate_when_there_is_no_prior_week() {
        let cfg = Config::default();
        let (now, mut reading) = midweek();
        reading.seven_day.pct = Some(2.0);
        let spend = [(FRI_14 + DAY, 4e6)];
        let s = project(&cfg, &reading, now, Some(&spend));
        assert_eq!(s["weekly_pct"], 2.0);
        assert_eq!(s["weekly_left_m"], 196.0);
        assert_eq!(s["level"], "OK");
    }

    #[test]
    fn w18_membership_keeps_resetless_controls_and_checks_each_window_independently() {
        let now = FRI_14 + 1.0;
        let mut reading = Reading {
            seen: FRI_14 - 1.0,
            five_hour: window(99.0, FRI_14 + HOUR),
            seven_day: window(10.0, FRI_14 + WEEK_S),
        };
        let ledger = reading.as_ledger(&Config::default().zone, now, FRI_14 - DAY);
        assert_eq!((ledger.weekly, ledger.session), (None, Some(99.0)));
        reading.seven_day.reset = None;
        assert_eq!(current_pct(&reading.seven_day, reading.seen, now, WEEK_S), Some(10.0));
        assert_eq!(current_pct(&reading.five_hour, now + 1.0, now, WINDOW_S), None);
        assert_eq!(current_pct(&window(1.0, now + WINDOW_S), now, now, WINDOW_S), Some(1.0));
    }

    #[test]
    fn expired_and_missing_windows_are_unknown_not_zero() {
        let cfg = Config::default();
        let (now, mut reading) = midweek();
        // The session window the meter saw has ended: no open window.
        reading.five_hour = window(88.0, now - 60.0);
        let spend = [(FRI_14 + DAY, 124e6)];
        let s = project(&cfg, &reading, now, Some(&spend));
        assert!(s["session_pct"].is_null());
        assert!(s["session_window"].is_null());
        assert!(s["session_window_src"].is_null());
        assert_eq!(s["session_left_m"], 47.7);
        assert_eq!(s["session_budget_m"], 47.7);
        assert_eq!(s["level"], "OK");
        assert_eq!(s["reading"], "2026-12-09T09:50:00-08:00,62");
        let line = s["pace_line"].as_str().unwrap();
        assert!(
            line.contains("session (5h) no open window (next message opens one; full = 47.7M)"),
            "{line}"
        );
        assert!(line.contains("left 76.0M = 1.6 full windows"), "{line}");

        // With neither a session meter nor a usable transcript scan, the window is unknown.
        reading.five_hour = Window::default();
        let s = project(&cfg, &reading, now, None);
        assert!(s["session_pct"].is_null());
        assert!(s["session_window"].is_null());
        assert!(s["session_left_m"].is_null());
        assert_eq!(s["level"], "OK");
        let line = s["pace_line"].as_str().unwrap();
        assert!(line.contains("session (5h) unknown"), "{line}");
        assert!(line.contains("OK: session unknown;"), "{line}");
        assert!(!line.contains("full windows"), "{line}");

        // The weekly window has rolled over since the observation: its percent is
        // unknown, the reset moves a whole week on, and the level is unknown.
        let (now, mut reading) = midweek();
        reading.seven_day = window(97.0, now - 60.0);
        let s = project(&cfg, &reading, now, Some(&spend));
        assert!(s["weekly_pct"].is_null());
        assert!(s["weekly_left_m"].is_null());
        assert!(s["level"].is_null());
        assert!(s["reading"].is_null());
        assert_eq!(s["reset_src"], "meter");
        let reset_epoch = now - 60.0 + 7.0 * DAY;
        assert_eq!(s["reset"], json!(cfg.zone.iso(reset_epoch).unwrap()));
        assert_eq!(s["session_pct"], 40.0);
        let line = s["pace_line"].as_str().unwrap();
        assert!(
            line.contains("weekly unknown (no current weekly meter reading;"),
            "{line}"
        );
        assert!(
            line.contains("| UNKNOWN: session has room; weekly pace unknown"),
            "{line}"
        );

        // No weekly window: the configured reset applies and the percent stays unknown.
        reading.seven_day = Window::default();
        let s = project(&cfg, &reading, now, None);
        assert!(s["weekly_pct"].is_null());
        assert_eq!(s["reset"], "2026-12-11T14:00:00-08:00");
        assert_eq!(s["reset_src"], "config");
        assert_eq!(s["weekly_elapsed_pct"], 69.0);
        assert!(s["level"].is_null());
    }

    #[test]
    fn weekly_rollover_preserves_a_session_stop_until_its_own_end() {
        let cfg = Config::default();
        let now = FRI_14 + 60.0;
        let reading = Reading {
            seen: now,
            five_hour: Window::default(),
            seven_day: window(1.0, FRI_14 + WEEK_S),
        };
        let resets = ResetTimes::from_reading(Some(&reading), now);
        let history = |ends| History::parse("2026-12-04T13:30,60,99\n", ends, &cfg.zone, now);
        let recorded = history("2026-12-04T17:00\n");
        let status = |at| {
            project_status(
                &cfg,
                Some(&reading),
                resets,
                at,
                Some((FRI_14, &[])),
                &recorded,
            )
        };
        let active = status(now);
        assert_eq!(active["weekly_pct"], 1.0);
        assert_eq!(active["session_window"], "12:00-17:00");
        assert_eq!(active["level"], "STOP");
        assert_eq!(active["session_pct"], 99.0);
        let configured = Config::from_value(&json!({"window_budget_m": 100}));
        let undercount = project_status(
            &configured,
            Some(&reading),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &[])),
            &recorded,
        );
        assert_eq!(undercount["level"], "STOP");
        assert_eq!(undercount["session_pct"], 99.0);
        assert!(undercount["session_left_m"].is_null());
        let ended = status(FRI_14 + 3.0 * HOUR);
        assert_eq!(ended["level"], "OK");
        assert!(ended["session_pct"].is_null());

        // Without a recorded end the session starts at the first message.
        let spend = [(FRI_14 - HOUR, 99e6)];
        let inferred = project_status(
            &cfg,
            Some(&reading),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history(""),
        );
        assert_eq!(inferred["session_window"], "13:00-18:00");
        assert_eq!(inferred["session_pct"], 99.0);
        assert_eq!(inferred["level"], "STOP");
    }

    #[test]
    fn stop_levels_name_the_limit_that_was_hit() {
        let cfg = Config::default();
        let (now, mut reading) = midweek();
        reading.five_hour.pct = Some(99.0);
        let s = project(&cfg, &reading, now, None);
        assert_eq!(s["level"], "STOP");
        let line = s["pace_line"].as_str().unwrap();
        assert!(
            line.contains(
                "STOP: session at 99%+: TaskStop running workflows now (resume them from cache \
                 after 13:00); launch nothing; agents die at 100%"
            ),
            "{line}"
        );
        reading.seven_day.pct = Some(99.4);
        let s = project(&cfg, &reading, now, None);
        assert_eq!(s["level"], "STOP");
        let line = s["pace_line"].as_str().unwrap();
        assert!(
            line.contains(
                "STOP: weekly at 99%+: TaskStop every workflow now and launch nothing before the \
                 reset; weekly OVER even pace by 30.4 pts: slow down, 100% before the reset is a \
                 failure"
            ),
            "{line}"
        );
        // Far under the ceiling.
        reading.seven_day.pct = Some(20.0);
        reading.five_hour.pct = Some(5.0);
        let line = project(&cfg, &reading, now, None)["pace_line"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            line.contains(
                "weekly UNDER pace by 49.0 pts: room to spend more across the windows left"
            ),
            "{line}"
        );
    }

    #[test]
    fn the_weekly_limit_warning_fires_when_it_runs_out_before_the_window() {
        let cfg = Config::default();
        let (now, mut reading) = midweek();
        reading.seven_day.pct = Some(96.0);
        let window_start = now - 2.0 * HOUR;
        // 96M is 96%: 4M left this week. The window holds 50M with 30M left.
        let spend = [(FRI_14 + DAY, 76e6), (window_start + 60.0, 20e6)];
        let s = project(&cfg, &reading, now, Some(&spend));
        assert_eq!(s["weekly_left_m"], 4.0);
        assert_eq!(s["session_left_m"], 30.0);
        let line = s["pace_line"].as_str().unwrap();
        assert!(
            line.ends_with(
                "; the WEEKLY limit runs out before this session window does: stop at 4.0M more"
            ),
            "{line}"
        );
    }

    #[test]
    fn a_low_session_reading_does_not_size_the_window_unless_the_budget_is_set() {
        let (now, mut reading) = midweek();
        reading.five_hour.pct = Some(4.0);
        let window_start = now - 2.0 * HOUR;
        let spend = [(FRI_14 + DAY, 100e6), (window_start + 60.0, 3e6)];
        let s = project(&Config::default(), &reading, now, Some(&spend));
        assert_eq!(s["session_pct"], 4.0);
        assert!(s["session_left_m"].is_null());
        assert_eq!(s["session_budget_src"], "config window_budget_m");
        let line = s["pace_line"].as_str().unwrap();
        assert!(
            line.contains("4% at 09:50 (the last reading, as read"),
            "{line}"
        );
        assert!(line.contains("window 40% elapsed) spent 3.0M |"), "{line}");
        assert!(!line.contains("full windows"), "{line}");

        // The user's own window budget sizes it.
        let cfg = Config::from_value(&json!({"window_budget_m": 60}));
        let s = project(&cfg, &reading, now, Some(&spend));
        assert_eq!(s["session_budget_m"], 60.0);
        assert_eq!(s["session_left_m"], 57.0);
        assert_eq!(s["session_budget_src"], "config window_budget_m");
    }

    #[test]
    fn manual_readings_preserve_early_resets_and_recorded_session_ends() {
        let cfg = Config::default();
        let (now, _) = midweek();
        let history = History::parse(
            "\u{feff}# comment\n2026-12-05T10:00-08:00,50\n2026-12-09T06:00,RESET,\n\
             2026-12-09T09:45,2,25\n2026-12-09T12:00,98,90\n",
            "2026-12-09T10:30,2026-12-09T05:40\n2026-12-09T13:00,2026-12-09T08:00\n",
            &cfg.zone,
            now,
        );
        let spend = [
            (FRI_14 + HOUR, 100e6),
            (now - 3.0 * HOUR, 3e6),
            (now - HOUR, 5e6),
            (now - 60.0, 2e6),
        ];
        let s = project_status(
            &cfg,
            None,
            ResetTimes::default(),
            now,
            Some((FRI_14, &spend)),
            &history,
        );
        assert_eq!(s["reset_src"], "config");
        assert_eq!(s["reading"], "2026-12-05T10:00-08:00,50");
        assert_eq!(s["weekly_pct"], 5.0);
        assert_eq!(s["weekly_left_m"], 190.0);
        // Wednesday 10:00 is 4 of the 56 hours since the RESET to Friday 14:00.
        assert_eq!(s["weekly_elapsed_pct"], 7.1);
        assert!(
            s["pace_line"]
                .as_str()
                .unwrap()
                .contains("even-pace ceiling 7.1%")
        );
        assert_eq!(s["session_window"], "08:00-13:00");
        assert_eq!(s["session_window_src"], "recorded");
        assert_eq!(s["session_pct"], 35.0);
        assert_eq!(s["session_left_m"], 13.0);
        assert_eq!(s["session_budget_m"], 20.0);
        assert!(
            s["pace_line"]
                .as_str()
                .unwrap()
                .contains("08:00-13:00 (end recorded) ~35%")
        );
    }

    #[test]
    fn a_session_straddling_the_scan_cutoff_uses_the_reading_until_coverage_is_complete() {
        let now = FRI_14 + HOUR;
        let history = History::parse(
            "2026-12-04T14:45,10,25\n",
            "2026-12-04T17:00\n",
            &Config::default().zone,
            now,
        );
        let spend = [(FRI_14 + 60.0, 20e6), (now - 60.0, 5e6)];
        for cfg in [
            Config::default(),
            Config::from_value(&json!({"window_budget_m": 60})),
        ] {
            let s = project_status(
                &cfg,
                None,
                ResetTimes::default(),
                now,
                Some((FRI_14, &spend)),
                &history,
            );
            assert_eq!(s["session_window"], "12:00-17:00");
            assert_eq!(s["session_pct"], 25.0);
            assert_eq!(s["session_budget_src"], "config window_budget_m");
            assert!(s["session_left_m"].is_null());
            assert!(!s["pace_line"].as_str().unwrap().contains("spent"));

            let s = project_status(
                &cfg,
                None,
                ResetTimes::default(),
                now,
                Some((FRI_14 - 2.0 * HOUR, &spend)),
                &history,
            );
            assert_eq!(s["session_budget_m"], 80.0);
            assert_eq!(s["session_left_m"], 55.0);
        }
    }

    #[test]
    fn previous_week_calibration_uses_its_own_spend_and_only_current_spend_counts() {
        let cfg = Config::default();
        let now = FRI_14 + HOUR;
        let history = History::parse(
            "2026-11-30T11:00:00-08:00,40,\n2026-12-04T14:40,1,\n",
            "",
            &cfg.zone,
            now,
        );
        let spend = [(FRI_14 - 5.0 * DAY, 80e6), (FRI_14 + 30.0 * 60.0, 2e6)];
        let s = project_status(
            &cfg,
            None,
            ResetTimes::default(),
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
        );
        assert_eq!(s["reading"], "2026-11-30T11:00:00-08:00,40,");
        assert_eq!(s["weekly_pct"], 1.0);
        assert_eq!(s["weekly_left_m"], 198.0);
        assert_eq!(s["session_window"], "14:30-19:30");
        assert!(s["session_window_src"].is_null());
        assert!(s["session_pct"].is_null());
        assert!(s["session_left_m"].is_null());
        assert!(
            s["pace_line"]
                .as_str()
                .unwrap()
                .contains("(budget from last week's reading)")
        );
        let s = project_status(
            &cfg,
            None,
            ResetTimes::default(),
            now,
            Some((FRI_14, &spend[1..])),
            &history,
        );
        assert_eq!(s["reading"], "2026-12-04T14:40,1,");
    }

    #[test]
    fn a_closed_window_shows_previous_size_but_an_unsized_open_one_has_no_remaining_budget() {
        let cfg = Config::default();
        let (now, _) = midweek();
        let history = History::parse(
            "2026-12-09T01:00,20,50\n2026-12-09T09:45,30,9\n",
            "2026-12-09T05:00\n2026-12-09T13:00\n",
            &cfg.zone,
            now,
        );
        let spend = [(now - 10.0 * HOUR, 10e6), (now - HOUR, 1e6)];
        let s = project_status(
            &cfg,
            None,
            ResetTimes::default(),
            now,
            Some((FRI_14, &spend)),
            &history,
        );
        assert_eq!(s["session_budget_m"], 20.0);
        assert_eq!(s["session_budget_src"], "reading Wed 01:00");
        assert_eq!(s["session_pct"], 9.0);
        assert!(s["session_left_m"].is_null());

        let s = project_status(
            &cfg,
            None,
            ResetTimes::default(),
            now + 5.0 * HOUR,
            Some((FRI_14, &spend)),
            &history,
        );
        assert!(s["session_window"].is_null());
        assert!(s["session_pct"].is_null());
        assert_eq!(s["session_left_m"], 20.0);
    }

    #[test]
    fn work_days_flatten_the_ceiling_on_days_off() {
        let cfg = Config::from_value(&json!({"work_days": [0, 1, 2, 3, 4]}));
        // Sunday noon: Friday 14:00-24:00 is the only work time so far (10 h of
        // 10 + 4*24 + 14 = 120 work hours in the week).
        let now = FRI_14 + 2.0 * DAY - 2.0 * HOUR;
        let reading = Reading {
            seen: now - 60.0,
            five_hour: Window::default(),
            seven_day: window(10.0, FRI_14 + 7.0 * DAY),
        };
        let s = project(&cfg, &reading, now, None);
        assert_eq!(s["weekly_elapsed_pct"], 8.3);
        assert_eq!(s["work_days"], json!([0, 1, 2, 3, 4]));
        let line = s["pace_line"].as_str().unwrap();
        assert!(
            line.contains("(even-pace ceiling 8.3%, work days Mon-Fri)"),
            "{line}"
        );
        // Every day: plain share of the week.
        let s = project(&Config::default(), &reading, now, None);
        assert_eq!(s["weekly_elapsed_pct"], 27.4);
    }

    #[test]
    fn auto_reset_off_and_misplaced_resets_use_the_configured_week() {
        let (now, mut reading) = midweek();
        // The meter says Thursday 09:00; the config says Friday 14:00.
        reading.seven_day.reset = Some(FRI_14 + 6.0 * DAY - 5.0 * HOUR);
        let s = project(&Config::default(), &reading, now, None);
        assert_eq!(s["reset"], "2026-12-10T09:00:00-08:00");
        assert_eq!(s["reset_src"], "meter");
        let off = Config::from_value(&json!({"auto_reset": false}));
        let s = project(&off, &reading, now, None);
        assert_eq!(s["reset"], "2026-12-11T14:00:00-08:00");
        assert_eq!(s["reset_src"], "config");
        assert_eq!(s["weekly_pct"], 62.0);
        // A reset more than a week past the observation cannot belong to it.
        reading.seven_day.reset = Some(now + 9.0 * DAY);
        let s = project(&Config::default(), &reading, now, None);
        assert_eq!(s["reset_src"], "config");
        // Same for a session end more than 5 hours out: the window is unknown.
        reading.five_hour.reset = Some(now + 6.0 * HOUR);
        let s = project(&Config::default(), &reading, now, None);
        assert!(s["session_window"].is_null());
        assert!(s["session_pct"].is_null());
    }

    fn prior_week_drift_fixture(now: f64, current_week_tokens: f64) -> (Config, History, Vec<(f64, f64)>) {
        let cfg = Config::from_value(&json!({"prior_week_drift_shadow_enabled": true}));
        // Prior week reading at 40% with 4,000,000 weighted tokens -> 100,000 tokens per 1%.
        let history = History::parse("2026-11-30T11:00:00-08:00,40,\n", "", &cfg.zone, now);
        let spend = vec![
            (FRI_14 - 5.0 * DAY, 4_000_000.0),
            (FRI_14 + 30.0 * 60.0, current_week_tokens),
        ];
        (cfg, history, spend)
    }

    fn verified_account_scope() -> DriftAccountScope<'static> {
        DriftAccountScope {
            calibration_account: Some("acct-primary"),
            meter_account: Some("acct-primary"),
        }
    }

    #[test]
    fn prior_week_drift_is_disabled_and_omitted_by_default() {
        let now = FRI_14 + DAY;
        let (enabled_cfg, history, spend) = prior_week_drift_fixture(now, 800_000.0);
        let default_cfg = Config::default();
        assert!(!default_cfg.prior_week_drift_shadow_enabled);

        let fresh_meter = Reading {
            seen: now - 60.0,
            five_hour: Window::default(),
            seven_day: window(1.2, FRI_14 + WEEK_S),
        };
        let resets = ResetTimes::from_reading(Some(&fresh_meter), now);

        let s_default = project_status_scoped(
            &default_cfg,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            verified_account_scope(),
        );
        assert!(!s_default.contains_key("prior_week_calibration"));
        assert!(!s_default.contains_key("weekly_calibration_src"));
        assert!(!s_default.contains_key("prior_week_drift"));
        assert_eq!(s_default["weekly_pct"], 8.0);
        assert_eq!(s_default["level"], "OK");

        // Direct evaluation also skips when the shadow config flag is off.
        let week_bounds = week(&default_cfg, now, resets);
        let count_start = history.count_start(week_bounds.unwrap().0, now);
        let direct = evaluate_prior_week_drift(
            &default_cfg,
            Some(WeeklyCalibrationSource::PriorWeek),
            Some(8.0),
            Some(14.3),
            None,
            week_bounds,
            count_start,
            Some(&fresh_meter),
            now,
            verified_account_scope(),
        );
        assert!(!direct.compared);
        assert!(!direct.drift_flagged);
        assert_eq!(direct.skip_reason, Some("shadow_disabled"));

        // Pacing fields match whether shadow diagnostics are enabled or disabled.
        let s_enabled = project_status_scoped(
            &enabled_cfg,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            verified_account_scope(),
        );
        assert_eq!(s_default["weekly_pct"], s_enabled["weekly_pct"]);
        assert_eq!(s_default["pace_line"], s_enabled["pace_line"]);
    }

    #[test]
    fn prior_week_drift_flags_source_shaped_fixture_without_changing_dispatch() {
        // 1 day into the week: elapsed = 14.3% -> 8.0% is "on_pace", 1.2% is "under_pace".
        let now = FRI_14 + DAY;
        let (cfg, history, spend) = prior_week_drift_fixture(now, 800_000.0);
        let fresh_meter = Reading {
            seen: now - 60.0,
            five_hour: Window::default(),
            seven_day: window(1.2, FRI_14 + WEEK_S),
        };
        let resets = ResetTimes::from_reading(Some(&fresh_meter), now);
        let s = project_status_scoped(
            &cfg,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            verified_account_scope(),
        );

        assert_eq!(s["prior_week_calibration"], true);
        assert_eq!(s["weekly_calibration_src"], "prior_week");
        assert_eq!(s["weekly_pct"], 8.0);
        assert_eq!(s["weekly_left_m"], 9.2);
        assert_eq!(s["level"], "OK");

        let drift = &s["prior_week_drift"];
        assert_eq!(drift["threshold_pts"], 5.0);
        assert_eq!(drift["prior_week_calibration"], true);
        assert_eq!(drift["calibration_source"], "prior_week");
        assert_eq!(drift["account_verified"], true);
        assert_eq!(drift["compared"], true);
        assert_eq!(drift["drift_flagged"], true);
        assert!(drift["skip_reason"].is_null());
        assert_eq!(drift["projected_pct"], 8.0);
        assert_eq!(drift["fresh_meter_pct"], 1.2);
        assert_eq!(drift["discrepancy_pts"], 6.8);
        assert_eq!(drift["projected_action"], "on_pace");
        assert_eq!(drift["meter_action"], "under_pace");
        assert_eq!(drift["action_differs"], true);

        // Zero dispatch/pacing behavior change: all pacing outputs match a projection
        // without the fresh meter's weekly percentage (only its reset boundary).
        let baseline_meter = Reading {
            seen: fresh_meter.seen,
            five_hour: Window::default(),
            seven_day: Window {
                pct: None,
                reset: Some(FRI_14 + WEEK_S),
            },
        };
        let baseline = project_status_scoped(
            &cfg,
            Some(&baseline_meter),
            ResetTimes::from_reading(Some(&baseline_meter), now),
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            verified_account_scope(),
        );
        for key in [
            "weekly_pct",
            "weekly_left_m",
            "weekly_elapsed_pct",
            "session_pct",
            "session_window",
            "session_window_src",
            "session_left_m",
            "session_budget_m",
            "session_budget_src",
            "reset",
            "reset_src",
            "level",
            "pace_line",
        ] {
            assert_eq!(s[key], baseline[key], "pacing field {key} must not change");
        }

        // Later in the week (elapsed = 42.9%): both 8.0% and 1.2% are "under_pace",
        // so drift is still flagged (6.8 pts) while action_differs is false.
        let later = FRI_14 + 3.0 * DAY;
        let later_meter = Reading {
            seen: later - 60.0,
            five_hour: Window::default(),
            seven_day: window(1.2, FRI_14 + WEEK_S),
        };
        let s_later = project_status_scoped(
            &cfg,
            Some(&later_meter),
            ResetTimes::from_reading(Some(&later_meter), later),
            later,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            verified_account_scope(),
        );
        assert_eq!(s_later["prior_week_drift"]["drift_flagged"], true);
        assert_eq!(s_later["prior_week_drift"]["discrepancy_pts"], 6.8);
        assert_eq!(s_later["prior_week_drift"]["projected_action"], "under_pace");
        assert_eq!(s_later["prior_week_drift"]["meter_action"], "under_pace");
        assert_eq!(s_later["prior_week_drift"]["action_differs"], false);
    }

    #[test]
    fn prior_week_drift_skips_cross_reset_boundary_readings() {
        // Case 1: Fresh reading observed just before the weekly reset (prior window).
        let now = FRI_14 + 60.0;
        let (cfg, history, spend) = prior_week_drift_fixture(now, 800_000.0);
        let prior_window_meter = Reading {
            seen: FRI_14 - 60.0,
            five_hour: Window::default(),
            seven_day: window(1.2, FRI_14),
        };
        let s = project_status_scoped(
            &cfg,
            Some(&prior_window_meter),
            ResetTimes::from_reading(Some(&prior_window_meter), now),
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            verified_account_scope(),
        );
        assert_eq!(s["prior_week_calibration"], true);
        assert_eq!(s["prior_week_drift"]["compared"], false);
        assert_eq!(s["prior_week_drift"]["drift_flagged"], false);
        assert_eq!(s["prior_week_drift"]["skip_reason"], "cross_reset_boundary");
        assert!(s["prior_week_drift"]["discrepancy_pts"].is_null());
        assert!(s["prior_week_drift"]["fresh_meter_pct"].is_null());
        assert!(s["prior_week_drift"]["action_differs"].is_null());

        // Case 2: Meter reset boundary differs from the configured week (auto_reset = false).
        let now = FRI_14 + DAY;
        let cfg_manual = Config::from_value(&json!({
            "auto_reset": false,
            "prior_week_drift_shadow_enabled": true,
        }));
        let shifted_reset_meter = Reading {
            seen: now - 60.0,
            five_hour: Window::default(),
            seven_day: window(1.2, FRI_14 + 6.0 * DAY),
        };
        let s_shifted = project_status_scoped(
            &cfg_manual,
            Some(&shifted_reset_meter),
            ResetTimes::from_reading(Some(&shifted_reset_meter), now),
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            verified_account_scope(),
        );
        assert_eq!(s_shifted["prior_week_drift"]["compared"], false);
        assert_eq!(s_shifted["prior_week_drift"]["drift_flagged"], false);
        assert_eq!(
            s_shifted["prior_week_drift"]["skip_reason"],
            "cross_reset_boundary"
        );

        // Case 3: Fresh reading taken before an early RESET boundary in history.
        let now_after_reset = FRI_14 + 65.0 * 60.0;
        let history_with_reset = History::parse(
            "2026-11-30T11:00:00-08:00,40,\n2026-12-04T15:00:00-08:00,RESET,\n",
            "",
            &cfg.zone,
            now_after_reset,
        );
        let spend_after_reset = [
            (FRI_14 - 5.0 * DAY, 4_000_000.0),
            (FRI_14 + 61.0 * 60.0, 800_000.0),
        ];
        let pre_reset_meter = Reading {
            seen: FRI_14 + 50.0 * 60.0,
            five_hour: Window::default(),
            seven_day: window(1.2, FRI_14 + WEEK_S),
        };
        let s_early = project_status_scoped(
            &cfg,
            Some(&pre_reset_meter),
            ResetTimes::from_reading(Some(&pre_reset_meter), now_after_reset),
            now_after_reset,
            Some((FRI_14 - WEEK_S, &spend_after_reset)),
            &history_with_reset,
            verified_account_scope(),
        );
        assert_eq!(s_early["prior_week_drift"]["compared"], false);
        assert_eq!(s_early["prior_week_drift"]["drift_flagged"], false);
        assert_eq!(
            s_early["prior_week_drift"]["skip_reason"],
            "cross_reset_boundary"
        );
    }

    #[test]
    fn prior_week_drift_skips_stale_meter_readings() {
        let now = FRI_14 + DAY;
        let (cfg, history, spend) = prior_week_drift_fixture(now, 800_000.0);
        // Default meter_max_age_min is 30 min (1800s); 1801s old is stale.
        let stale_meter = Reading {
            seen: now - 1801.0,
            five_hour: Window::default(),
            seven_day: window(1.2, FRI_14 + WEEK_S),
        };
        let s = project_status_scoped(
            &cfg,
            Some(&stale_meter),
            ResetTimes::from_reading(Some(&stale_meter), now),
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            verified_account_scope(),
        );
        assert_eq!(s["prior_week_calibration"], true);
        assert_eq!(s["weekly_pct"], 8.0);
        assert_eq!(s["prior_week_drift"]["compared"], false);
        assert_eq!(s["prior_week_drift"]["drift_flagged"], false);
        assert_eq!(s["prior_week_drift"]["skip_reason"], "stale_meter");
        assert!(s["prior_week_drift"]["discrepancy_pts"].is_null());
        assert!(s["prior_week_drift"]["fresh_meter_pct"].is_null());
        assert!(s["prior_week_drift"]["action_differs"].is_null());
    }

    #[test]
    fn prior_week_drift_does_not_flag_small_gaps_below_threshold() {
        let now = FRI_14 + DAY;
        // 400,000 tokens -> 4.0% projected vs 1.2% fresh meter -> 2.8 pt gap (< 5.0).
        let (cfg, history, spend_small) = prior_week_drift_fixture(now, 400_000.0);
        let fresh_meter = Reading {
            seen: now - 60.0,
            five_hour: Window::default(),
            seven_day: window(1.2, FRI_14 + WEEK_S),
        };
        let resets = ResetTimes::from_reading(Some(&fresh_meter), now);
        let s = project_status_scoped(
            &cfg,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend_small)),
            &history,
            verified_account_scope(),
        );
        assert_eq!(s["prior_week_calibration"], true);
        assert_eq!(s["weekly_pct"], 4.0);
        assert_eq!(s["prior_week_drift"]["compared"], true);
        assert_eq!(s["prior_week_drift"]["drift_flagged"], false);
        assert_eq!(s["prior_week_drift"]["discrepancy_pts"], 2.8);
        assert!(s["prior_week_drift"]["skip_reason"].is_null());

        // 4.9 pts (< 5.0) stays unflagged; exact 5.0 pts (>= 5.0) flags.
        let (_, _, spend_49) = prior_week_drift_fixture(now, 610_000.0);
        let s_49 = project_status_scoped(
            &cfg,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend_49)),
            &history,
            verified_account_scope(),
        );
        assert_eq!(s_49["prior_week_drift"]["compared"], true);
        assert_eq!(s_49["prior_week_drift"]["discrepancy_pts"], 4.9);
        assert_eq!(s_49["prior_week_drift"]["drift_flagged"], false);

        let (_, _, spend_50) = prior_week_drift_fixture(now, 620_000.0);
        let s_50 = project_status_scoped(
            &cfg,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend_50)),
            &history,
            verified_account_scope(),
        );
        assert_eq!(s_50["prior_week_drift"]["compared"], true);
        assert_eq!(s_50["prior_week_drift"]["discrepancy_pts"], 5.0);
        assert_eq!(s_50["prior_week_drift"]["drift_flagged"], true);
    }

    #[test]
    fn prior_week_drift_respects_configured_threshold() {
        let now = FRI_14 + DAY;
        let fresh_meter = Reading {
            seen: now - 60.0,
            five_hour: Window::default(),
            seven_day: window(1.2, FRI_14 + WEEK_S),
        };
        let resets = ResetTimes::from_reading(Some(&fresh_meter), now);

        // 6.8 pt discrepancy stays unflagged when threshold is raised to 7.0.
        let (_, history, spend_68) = prior_week_drift_fixture(now, 800_000.0);
        let cfg_high = Config::from_value(&json!({
            "prior_week_drift_shadow_enabled": true,
            "prior_week_drift_threshold_pts": 7.0,
        }));
        let s_high = project_status_scoped(
            &cfg_high,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend_68)),
            &history,
            verified_account_scope(),
        );
        assert_eq!(s_high["prior_week_drift"]["threshold_pts"], 7.0);
        assert_eq!(s_high["prior_week_drift"]["compared"], true);
        assert_eq!(s_high["prior_week_drift"]["discrepancy_pts"], 6.8);
        assert_eq!(s_high["prior_week_drift"]["drift_flagged"], false);

        // 2.8 pt discrepancy flags when threshold is lowered to 2.5.
        let (_, _, spend_28) = prior_week_drift_fixture(now, 400_000.0);
        let cfg_low = Config::from_value(&json!({
            "prior_week_drift_shadow_enabled": true,
            "prior_week_drift_threshold_pts": 2.5,
        }));
        let s_low = project_status_scoped(
            &cfg_low,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend_28)),
            &history,
            verified_account_scope(),
        );
        assert_eq!(s_low["prior_week_drift"]["threshold_pts"], 2.5);
        assert_eq!(s_low["prior_week_drift"]["compared"], true);
        assert_eq!(s_low["prior_week_drift"]["discrepancy_pts"], 2.8);
        assert_eq!(s_low["prior_week_drift"]["drift_flagged"], true);
    }

    #[test]
    fn prior_week_drift_skips_unverified_different_accounts_and_current_week_calibration() {
        let now = FRI_14 + DAY;
        let (cfg, history, spend) = prior_week_drift_fixture(now, 800_000.0);
        let fresh_meter = Reading {
            seen: now - 60.0,
            five_hour: Window::default(),
            seven_day: window(1.2, FRI_14 + WEEK_S),
        };
        let resets = ResetTimes::from_reading(Some(&fresh_meter), now);

        // Missing both account IDs -> skip as unverified_account (never claim verified match).
        let s_both_missing = project_status(
            &cfg,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
        );
        assert_eq!(s_both_missing["prior_week_calibration"], true);
        assert_eq!(s_both_missing["prior_week_drift"]["account_verified"], false);
        assert_eq!(s_both_missing["prior_week_drift"]["compared"], false);
        assert_eq!(s_both_missing["prior_week_drift"]["drift_flagged"], false);
        assert_eq!(
            s_both_missing["prior_week_drift"]["skip_reason"],
            "unverified_account"
        );

        // Mismatched accounts -> skip comparison as different_account.
        let s_diff = project_status_scoped(
            &cfg,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            DriftAccountScope {
                calibration_account: Some("acct-primary"),
                meter_account: Some("acct-secondary"),
            },
        );
        assert_eq!(s_diff["prior_week_calibration"], true);
        assert_eq!(s_diff["prior_week_drift"]["account_verified"], false);
        assert_eq!(s_diff["prior_week_drift"]["compared"], false);
        assert_eq!(s_diff["prior_week_drift"]["drift_flagged"], false);
        assert_eq!(s_diff["prior_week_drift"]["skip_reason"], "different_account");

        // Missing one side's account (or blank) -> skip comparison as unverified_account.
        for scope in [
            DriftAccountScope {
                calibration_account: Some("acct-primary"),
                meter_account: None,
            },
            DriftAccountScope {
                calibration_account: Some("  "),
                meter_account: Some("acct-primary"),
            },
        ] {
            let s_unverified = project_status_scoped(
                &cfg,
                Some(&fresh_meter),
                resets,
                now,
                Some((FRI_14 - WEEK_S, &spend)),
                &history,
                scope,
            );
            assert_eq!(s_unverified["prior_week_drift"]["account_verified"], false);
            assert_eq!(s_unverified["prior_week_drift"]["compared"], false);
            assert_eq!(
                s_unverified["prior_week_drift"]["skip_reason"],
                "unverified_account"
            );
        }

        // Matching accounts (case-insensitive) -> verified, compares, and flags drift.
        let s_same = project_status_scoped(
            &cfg,
            Some(&fresh_meter),
            resets,
            now,
            Some((FRI_14 - WEEK_S, &spend)),
            &history,
            DriftAccountScope {
                calibration_account: Some("Acct-Primary"),
                meter_account: Some("acct-primary"),
            },
        );
        assert_eq!(s_same["prior_week_drift"]["account_verified"], true);
        assert_eq!(s_same["prior_week_drift"]["compared"], true);
        assert_eq!(s_same["prior_week_drift"]["drift_flagged"], true);

        // Current-week calibration (>= CAL_MIN_PCT) tags prior_week_calibration = false.
        let (mid_now, mid_reading) = midweek();
        let mid_spend = [(FRI_14 + DAY, 124e6)];
        let s_curr = project(&cfg, &mid_reading, mid_now, Some(&mid_spend));
        assert_eq!(s_curr["prior_week_calibration"], false);
        assert_eq!(s_curr["weekly_calibration_src"], "current_week");
        assert_eq!(s_curr["prior_week_drift"]["compared"], false);
        assert_eq!(
            s_curr["prior_week_drift"]["skip_reason"],
            "not_prior_week_calibration"
        );
    }
}
