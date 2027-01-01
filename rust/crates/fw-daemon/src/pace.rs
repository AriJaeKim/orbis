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
pub(crate) const HOLD_AT: f64 = STOP_AT;
/// Weekly or session percent at which running work must stop (`usage_watch.STOP_AT`).
pub(crate) const STOP_AT: f64 = fw_core::pacing::burn_plan::HARD_CAP_PCT;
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
    window.pct.filter(|pct| (0.0..=100.0).contains(pct)).filter(|_| {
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
#[allow(
    clippy::too_many_arguments,
    reason = "each argument is an independent, separately missing usage reading"
)]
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

mod projection;
pub(crate) use projection::project_status;

#[cfg(test)]
mod tests;
