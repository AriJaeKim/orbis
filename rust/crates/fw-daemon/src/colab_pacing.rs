//! Colab Compute Unit (CLB) monthly pacing calculator for `fw-daemon`.
//!
//! Tracks settled Compute Units (CUs) across local Colab warm-server budget
//! files against the monthly banked CU allowance so Fleet Watch can surface
//! `under_pace` / `catch_up` headroom alongside Claude, Codex, and Gemini.
#![forbid(unsafe_code)]

use std::{
    fs,
    path::{Path, PathBuf},
};

use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc};
use serde::{Deserialize, Serialize};

pub const DEFAULT_MONTHLY_BANKED_CU: f64 = 2974.0;
pub(crate) const DEFAULT_T4_CAP_CU: f64 = 10.0;
pub const AT_CAP_PCT: f64 = 98.0;
pub const BUDGET_LABEL: &str = "fleet_watch_planning_budget";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColabPaceLevel {
    UnderPace,
    OnPace,
    OverPace,
    AtCap,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ColabPacingConfig {
    pub monthly_banked_cu: f64,
    pub per_session_cap_cu: f64,
}

impl Default for ColabPacingConfig {
    fn default() -> Self {
        Self {
            monthly_banked_cu: DEFAULT_MONTHLY_BANKED_CU,
            per_session_cap_cu: DEFAULT_T4_CAP_CU,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
struct BudgetFile {
    #[serde(default)]
    spent: Option<f64>,
    #[serde(default)]
    active: Option<serde_json::Value>,
    #[serde(default, alias = "period")]
    period_id: Option<String>,
}

/// Period-scoped snapshot of Fleet Watch's local Colab planning budget ledgers.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ColabBudgetSnapshot {
    pub period_id: String,
    pub budget_label: &'static str,
    pub used_cu: f64,
    pub committed_cu: f64,
    pub active_runtimes: usize,
    pub sources_included: Vec<String>,
    pub sources_missing_or_unreadable: Vec<String>,
    pub sources_out_of_period: Vec<String>,
    pub coverage_complete: bool,
    pub commitment_coverage_complete: bool,
    pub verified_provider_balance_cu: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ColabPacingReport {
    pub provider: &'static str,
    pub period_id: String,
    pub budget_label: &'static str,
    pub banked_cu: f64,
    pub used_cu: f64,
    pub remaining_cu: f64,
    pub committed_cu: f64,
    pub remaining_after_commitments_cu: Option<f64>,
    pub available_headroom_cu: Option<f64>,
    pub used_pct: f64,
    pub month_elapsed_pct: f64,
    pub gap_pts: f64,
    pub days_remaining: f64,
    pub daily_target_cu: f64,
    pub active_runtimes: usize,
    pub pace_level: ColabPaceLevel,
    pub dispatch_recommended: bool,
    pub coverage_complete: bool,
    pub commitment_coverage_complete: bool,
    pub sources_included: Vec<String>,
    pub sources_missing_or_unreadable: Vec<String>,
    pub verified_provider_balance_cu: Option<f64>,
    pub recommended_action: String,
    pub as_of_utc: String,
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let start = NaiveDate::from_ymd_opt(year, month, 1).expect("valid month start");
    let next = NaiveDate::from_ymd_opt(next_year, next_month, 1).expect("valid next month");
    (next - start).num_days() as u32
}

/// Format the Fleet Watch UTC monthly budget period ID (`YYYY-MM`) for `now`.
pub fn period_id_utc(now: DateTime<Utc>) -> String {
    format!("{:04}-{:02}", now.year(), now.month())
}

fn is_valid_period_id(period_id: &str) -> bool {
    let bytes = period_id.as_bytes();
    if bytes.len() != 7 || bytes[4] != b'-' {
        return false;
    }
    let year_ok = bytes[..4].iter().all(u8::is_ascii_digit);
    let month: Option<u32> = period_id[5..7].parse().ok();
    year_ok && matches!(month, Some(1..=12))
}

/// Sum settled CUs and active runtime count across one or more `budget.json` files.
/// Missing or unreadable files are skipped gracefully so offline hosts still report.
pub fn read_budget_files(paths: &[&Path]) -> (f64, usize) {
    let (total_spent, active_count, _, _) = read_budget_files_with_commitments(paths);
    (total_spent, active_count)
}

fn read_budget_files_with_commitments(paths: &[&Path]) -> (f64, usize, f64, bool) {
    let mut total_spent = 0.0_f64;
    let mut active_count = 0_usize;
    let mut committed_cu = 0.0_f64;
    let mut commitment_coverage_complete = true;
    for path in paths {
        if let Ok(raw) = fs::read_to_string(path)
            && let Ok(parsed) = serde_json::from_str::<BudgetFile>(&raw)
        {
            if let Some(spent) = parsed.spent
                && spent.is_finite()
                && spent >= 0.0
            {
                let total = total_spent + spent;
                if total.is_finite() {
                    total_spent = total;
                } else {
                    total_spent = f64::MAX;
                    commitment_coverage_complete = false;
                }
            }
            if let Some(active) = parsed.active.as_ref() {
                active_count += 1;
                if let Some(commitment) = active_commitment_cu(active) {
                    let total = committed_cu + commitment;
                    if total.is_finite() {
                        committed_cu = total;
                    } else {
                        commitment_coverage_complete = false;
                    }
                } else {
                    commitment_coverage_complete = false;
                }
            }
        }
    }
    (
        total_spent,
        active_count,
        committed_cu,
        commitment_coverage_complete,
    )
}

const COLAB_WARM_DIRS: [&str; 11] = [
    "qwen4-colab-h100-warm",
    "qwen4-colab-g4-warm",
    "qwen4-colab-warm",
    "qwen4-colab-a100-warm",
    "qwen4-colab-t4-warm",
    "qwen-colab-t4-warm",
    "qwen4-abliterated-colab-a100-warm",
    "qwen4-abliterated-colab-l4-warm",
    "qwen4-abliterated-colab-t4-warm",
    "qwen4-abliterated-colab-h100-warm",
    "qwen4-abliterated-colab-g4-warm",
];

/// Enumerate expected Colab warm-server `budget.json` paths inside a `.fleet-watch` root.
pub fn default_budget_paths_in(fw_dir: &Path) -> Vec<PathBuf> {
    COLAB_WARM_DIRS
        .iter()
        .map(|dir| fw_dir.join(dir).join("budget.json"))
        .collect()
}

/// Default local Colab warm-server budget files under `~/.fleet-watch/`.
pub fn default_budget_paths() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .or_else(|| std::env::var_os("HOME"))
    else {
        return Vec::new();
    };
    default_budget_paths_in(&PathBuf::from(home).join(".fleet-watch"))
}

/// This month's settled and committed CU for token economics. Balances that no
/// readable current-period ledger reports stay unknown.
pub(crate) fn cu_attribution(paths: &[PathBuf], now: DateTime<Utc>) -> serde_json::Value {
    let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let snapshot = read_budget_snapshot(&refs, &period_id_utc(now));
    let known = !snapshot.sources_included.is_empty();
    serde_json::json!({
        "period_id": snapshot.period_id,
        "used_cu": known.then_some(snapshot.used_cu),
        "committed_cu": (known && snapshot.commitment_coverage_complete)
            .then_some(snapshot.committed_cu),
        "coverage_complete": snapshot.coverage_complete,
    })
}

/// Read budget files (or [`default_budget_paths`] when `paths` is `None`) and evaluate pacing.
pub fn evaluate_colab_pacing_from_paths(
    paths: Option<&[PathBuf]>,
    now: DateTime<Utc>,
) -> ColabPacingReport {
    let owned_defaults;
    let slice = match paths {
        Some(custom) => custom,
        None => {
            owned_defaults = default_budget_paths();
            &owned_defaults
        }
    };
    let refs: Vec<&Path> = slice.iter().map(PathBuf::as_path).collect();
    // Preserve the endpoint's legacy acceptance of warm-worker ledgers without a period_id.
    // Period-aware callers use read_budget_snapshot directly for source coverage reporting.
    let (used_cu, active_runtimes, committed_cu, commitment_coverage_complete) =
        read_budget_files_with_commitments(&refs);
    let snapshot = ColabBudgetSnapshot {
        period_id: period_id_utc(now),
        budget_label: BUDGET_LABEL,
        used_cu: round2(used_cu),
        committed_cu: round2(committed_cu),
        active_runtimes,
        sources_included: Vec::new(),
        sources_missing_or_unreadable: Vec::new(),
        sources_out_of_period: Vec::new(),
        coverage_complete: true,
        commitment_coverage_complete,
        verified_provider_balance_cu: None,
    };
    evaluate_colab_pacing_snapshot(&snapshot, &ColabPacingConfig::default(), now)
}

/// Read local `budget.json` ledgers for `period_id` (`YYYY-MM`), tracking source coverage.
///
/// Missing, unreadable, undated, and out-of-period balances are excluded from `used_cu`.
/// Missing, unreadable, or undated ledgers mark `coverage_complete = false`.
pub fn read_budget_snapshot(paths: &[&Path], period_id: &str) -> ColabBudgetSnapshot {
    budget_snapshot(paths, period_id, false)
}

// Keep legacy undated subtotals visible without certifying current-period coverage.
pub(crate) fn live_budget_snapshot(paths: &[&Path], period_id: &str) -> ColabBudgetSnapshot {
    budget_snapshot(paths, period_id, true)
}

fn budget_snapshot(paths: &[&Path], period_id: &str, show_undated: bool) -> ColabBudgetSnapshot {
    let mut used_cu = 0.0_f64;
    let mut committed_cu = 0.0_f64;
    let mut active_runtimes = 0_usize;
    let mut commitment_coverage_complete = true;
    let mut sources_included = Vec::new();
    let mut sources_missing_or_unreadable = Vec::new();
    let mut sources_out_of_period = Vec::new();

    for path in paths {
        let label = path.display().to_string();
        let Ok(raw) = fs::read_to_string(path) else {
            sources_missing_or_unreadable.push(label);
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<BudgetFile>(&raw) else {
            sources_missing_or_unreadable.push(label);
            continue;
        };
        let Some(spent) = parsed.spent.filter(|v| v.is_finite() && *v >= 0.0) else {
            sources_missing_or_unreadable.push(label);
            continue;
        };
        let file_period = parsed
            .period_id
            .as_deref()
            .map(str::trim)
            .filter(|p| is_valid_period_id(p));
        match file_period {
            None if show_undated && parsed.period_id.is_none() => {
                sources_missing_or_unreadable.push(label.clone());
            }
            None => {
                sources_missing_or_unreadable.push(label);
                continue;
            }
            Some(period) if period != period_id => {
                sources_out_of_period.push(label);
                continue;
            }
            Some(_) => {}
        }

        let total = used_cu + spent;
        if !total.is_finite() {
            if !(show_undated && file_period.is_none()) {
                sources_missing_or_unreadable.push(label);
            }
            continue;
        }
        used_cu = total;
        if let Some(active) = parsed.active.as_ref() {
            active_runtimes += 1;
            if let Some(commitment) = active_commitment_cu(active) {
                let total = committed_cu + commitment;
                if total.is_finite() {
                    committed_cu = total;
                } else {
                    commitment_coverage_complete = false;
                }
            } else {
                commitment_coverage_complete = false;
            }
        }
        sources_included.push(label);
    }

    let coverage_complete = !paths.is_empty() && sources_missing_or_unreadable.is_empty();

    ColabBudgetSnapshot {
        period_id: period_id.to_owned(),
        budget_label: BUDGET_LABEL,
        used_cu: round2(used_cu),
        committed_cu: round2(committed_cu),
        active_runtimes,
        sources_included,
        sources_missing_or_unreadable,
        sources_out_of_period,
        coverage_complete,
        commitment_coverage_complete,
        verified_provider_balance_cu: None,
    }
}

/// Whether settled spend plus active reservations reaches [`AT_CAP_PCT`] of the monthly
/// allowance. An empty allowance is always at cap; invalid inputs count as zero.
pub(crate) fn monthly_cap_reached(used_cu: f64, committed_cu: f64, banked_cu: f64) -> bool {
    let known = |v: f64| if v.is_finite() { v.max(0.0) } else { 0.0 };
    let banked = known(banked_cu);
    banked <= 0.0 || (known(used_cu) + known(committed_cu)) / banked * 100.0 >= AT_CAP_PCT
}

/// Compute monthly CLB pacing report at `now` for the given spent CUs and config.
pub fn evaluate_colab_pacing(
    used_cu: f64,
    active_runtimes: usize,
    config: &ColabPacingConfig,
    now: DateTime<Utc>,
) -> ColabPacingReport {
    let snapshot = ColabBudgetSnapshot {
        period_id: period_id_utc(now),
        budget_label: BUDGET_LABEL,
        used_cu,
        committed_cu: 0.0,
        active_runtimes,
        sources_included: Vec::new(),
        sources_missing_or_unreadable: Vec::new(),
        sources_out_of_period: Vec::new(),
        coverage_complete: true,
        commitment_coverage_complete: true,
        verified_provider_balance_cu: None,
    };
    evaluate_colab_pacing_snapshot(&snapshot, config, now)
}

/// Compute monthly CLB pacing report at `now` from a period-aware `ColabBudgetSnapshot`.
///
/// When `snapshot.coverage_complete` is `false`, the known current-period subtotal is still
/// reported, while positive/under-pace dispatch recommendations are suppressed.
///
/// The monthly cap counts active reservations as well as settled spend. `used_pct` and
/// `gap_pts` stay settled-only, so a reservation holds dispatch without looking like spend.
pub fn evaluate_colab_pacing_snapshot(
    snapshot: &ColabBudgetSnapshot,
    config: &ColabPacingConfig,
    now: DateTime<Utc>,
) -> ColabPacingReport {
    let banked = config.monthly_banked_cu.max(0.0);
    let used = if snapshot.used_cu.is_finite() && snapshot.used_cu > 0.0 {
        snapshot.used_cu
    } else {
        0.0
    };
    let remaining = (banked - used).max(0.0);
    let committed = if snapshot.committed_cu.is_finite() && snapshot.committed_cu > 0.0 {
        snapshot.committed_cu
    } else {
        0.0
    };
    let available_headroom = if snapshot.coverage_complete && snapshot.commitment_coverage_complete
    {
        Some((remaining - committed).max(0.0))
    } else {
        None
    };
    let planning_remaining = available_headroom.unwrap_or(remaining);

    let total_days = f64::from(days_in_month(now.year(), now.month()));
    let day_index = f64::from(now.day().saturating_sub(1));
    let secs_into_day = f64::from(now.num_seconds_from_midnight());
    let elapsed_days = (day_index + secs_into_day / 86_400.0).clamp(0.0, total_days);
    let days_remaining = (total_days - elapsed_days).max(0.0);

    let month_elapsed_pct = if total_days > 0.0 {
        (elapsed_days / total_days) * 100.0
    } else {
        0.0
    };
    let used_pct = if banked > 0.0 {
        (used / banked) * 100.0
    } else {
        100.0
    };
    let gap_pts = used_pct - month_elapsed_pct;
    let daily_target_cu = if days_remaining > 0.25 {
        planning_remaining / days_remaining
    } else {
        planning_remaining
    };

    let pace_level = if monthly_cap_reached(used, committed, banked) {
        ColabPaceLevel::AtCap
    } else if gap_pts <= -3.0 {
        ColabPaceLevel::UnderPace
    } else if gap_pts <= 3.0 {
        ColabPaceLevel::OnPace
    } else {
        ColabPaceLevel::OverPace
    };

    let (dispatch_recommended, recommended_action) = if !snapshot.coverage_complete
        || !snapshot.commitment_coverage_complete
    {
        (
            false,
            format!(
                "Fleet Watch planning budget ({}) for {} has incomplete source or active-commitment coverage: showing known subtotal {:.2} CU; Colab dispatch recommendation suppressed until reconciliation.",
                snapshot.budget_label, snapshot.period_id, used
            ),
        )
    } else if available_headroom.is_some_and(|headroom| headroom <= 0.0) {
        (
            false,
            "No Colab planning headroom remains after active commitments; hold dispatch until reconciliation or settlement.".to_owned(),
        )
    } else {
        match pace_level {
            ColabPaceLevel::AtCap if !monthly_cap_reached(used, 0.0, banked) => (
                false,
                format!(
                    "Settled spend plus {committed:.2} CU of active commitments reaches the {AT_CAP_PCT:.0}% monthly cap; hold new Colab dispatch until they settle."
                ),
            ),
            ColabPaceLevel::AtCap => (
                false,
                "Hold Colab dispatch until next monthly CU reset.".to_owned(),
            ),
            ColabPaceLevel::UnderPace => (
                true,
                format!(
                    "Under pace ({gap_pts:+.1} pts): offload reviews/tests/LLM calls to Colab (~{daily_target_cu:.1} CU/day available)."
                ),
            ),
            ColabPaceLevel::OnPace => (
                false,
                format!(
                    "On pace ({gap_pts:+.1} pts): keep steady Colab offload (~{daily_target_cu:.1} CU/day)."
                ),
            ),
            ColabPaceLevel::OverPace => (
                false,
                format!(
                    "Ahead of pace ({gap_pts:+.1} pts): reserve remaining {planning_remaining:.1} CU for high-value GPU jobs."
                ),
            ),
        }
    };

    ColabPacingReport {
        provider: "colab",
        period_id: snapshot.period_id.clone(),
        budget_label: snapshot.budget_label,
        banked_cu: round2(banked),
        used_cu: round2(used),
        remaining_cu: round2(remaining),
        committed_cu: round2(committed),
        remaining_after_commitments_cu: available_headroom.map(round2),
        available_headroom_cu: available_headroom.map(round2),
        used_pct: round2(used_pct),
        month_elapsed_pct: round2(month_elapsed_pct),
        gap_pts: round2(gap_pts),
        days_remaining: round2(days_remaining),
        daily_target_cu: round2(daily_target_cu),
        active_runtimes: snapshot.active_runtimes,
        pace_level,
        dispatch_recommended,
        coverage_complete: snapshot.coverage_complete,
        commitment_coverage_complete: snapshot.commitment_coverage_complete,
        sources_included: snapshot.sources_included.clone(),
        sources_missing_or_unreadable: snapshot.sources_missing_or_unreadable.clone(),
        verified_provider_balance_cu: snapshot.verified_provider_balance_cu,
        recommended_action,
        as_of_utc: now.to_rfc3339(),
    }
}

fn active_commitment_cu(active: &serde_json::Value) -> Option<f64> {
    ["committed_cu", "reserved_cu"].into_iter().find_map(|key| {
        active
            .get(key)
            .and_then(serde_json::Value::as_f64)
            .filter(|value| value.is_finite() && *value >= 0.0)
    })
}

fn round1(v: f64) -> f64 {
    if v.abs() <= f64::MAX / 10.0 {
        (v * 10.0).round() / 10.0
    } else {
        v
    }
}

fn round2(v: f64) -> f64 {
    if v.abs() <= f64::MAX / 100.0 {
        (v * 100.0).round() / 100.0
    } else {
        v
    }
}

/// Populate `total_cu`, `day_elapsed_pct`, `daily_used_cu`, and `daily_used_pct`
/// on a serialized [`ColabPacingReport`] JSON object so `/v1/colab/pacing` and
/// `/v1/live` expose identical plan/meter totals.
pub(crate) fn insert_daily_and_total_cu_fields(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    report: &ColabPacingReport,
    now: DateTime<Utc>,
) {
    let day_elapsed_pct = round1((f64::from(now.num_seconds_from_midnight()) / 86_400.0) * 100.0);
    let daily_used_cu = if report.used_cu > 0.0 {
        round2(report.used_cu.min(report.daily_target_cu))
    } else {
        0.0
    };
    let daily_used_pct = if report.daily_target_cu > 0.0 {
        round1(((daily_used_cu / report.daily_target_cu) * 100.0).min(100.0))
    } else {
        0.0
    };
    obj.insert("total_cu".into(), serde_json::json!(report.banked_cu));
    obj.insert("day_elapsed_pct".into(), serde_json::json!(day_elapsed_pct));
    obj.insert("daily_used_cu".into(), serde_json::json!(daily_used_cu));
    obj.insert("daily_used_pct".into(), serde_json::json!(daily_used_pct));
}

#[cfg(test)]
#[path = "colab_pacing_edge_tests.rs"]
mod edge_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn dec7_low_usage_reports_under_pace_and_daily_target() {
        let cfg = ColabPacingConfig::default();
        let now = utc("2026-12-07T23:26:00Z");
        let report = evaluate_colab_pacing(1.58, 0, &cfg, now);
        assert_eq!(report.pace_level, ColabPaceLevel::UnderPace);
        assert!(report.gap_pts < -20.0);
        assert!(report.daily_target_cu > 120.0 && report.daily_target_cu < 130.0);
        assert_eq!(report.remaining_cu, 2972.42);

        let mut map = serde_json::Map::new();
        insert_daily_and_total_cu_fields(&mut map, &report, now);
        assert_eq!(map["total_cu"], serde_json::json!(2974.0));
        assert_eq!(map["daily_used_cu"], serde_json::json!(1.58));
        assert!(map["daily_used_pct"].as_f64().unwrap() > 0.0);
        assert!(map["day_elapsed_pct"].as_f64().unwrap() > 95.0);
    }

    #[test]
    fn mid_month_matching_usage_reports_on_pace() {
        let cfg = ColabPacingConfig {
            monthly_banked_cu: 1000.0,
            per_session_cap_cu: 50.0,
        };
        // Mid-point of 30-day April = 50% elapsed
        let report = evaluate_colab_pacing(505.0, 1, &cfg, utc("2026-04-16T00:00:00Z"));
        assert_eq!(report.pace_level, ColabPaceLevel::OnPace);
        assert_eq!(report.active_runtimes, 1);
    }

    #[test]
    fn high_usage_reports_over_pace_and_at_cap() {
        let cfg = ColabPacingConfig {
            monthly_banked_cu: 1000.0,
            per_session_cap_cu: 50.0,
        };
        let over = evaluate_colab_pacing(700.0, 0, &cfg, utc("2026-04-16T00:00:00Z"));
        assert_eq!(over.pace_level, ColabPaceLevel::OverPace);

        let cap = evaluate_colab_pacing(985.0, 0, &cfg, utc("2026-04-16T00:00:00Z"));
        assert_eq!(cap.pace_level, ColabPaceLevel::AtCap);
    }

    #[test]
    fn read_budget_files_sums_valid_and_ignores_missing() {
        let dir = std::env::temp_dir().join("fw-colab-pacing-test");
        let _ = fs::create_dir_all(&dir);
        let f1 = dir.join("b1.json");
        let f2 = dir.join("b2.json");
        let missing = dir.join("missing.json");
        fs::write(&f1, r#"{"spent": 0.92, "active": null}"#).unwrap();
        fs::write(&f2, r#"{"spent": 0.66, "active": {"id": "t4"}}"#).unwrap();

        let (spent, active) = read_budget_files(&[f1.as_path(), f2.as_path(), missing.as_path()]);
        assert!((spent - 1.58).abs() < 1e-6);
        assert_eq!(active, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_required_ledger_shows_current_period_subtotal_and_suppresses_dispatch() {
        let dir = std::env::temp_dir().join("fw-colab-budget-missing-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let prior = dir.join("prior.json");
        let current = dir.join("current.json");
        let missing = dir.join("missing.json");

        fs::write(
            &prior,
            r#"{"period_id": "2026-11", "spent": 40.0, "active": {"id": "old"}}"#,
        )
        .unwrap();
        fs::write(
            &current,
            r#"{"period_id": "2026-12", "spent": 5.0, "active": null}"#,
        )
        .unwrap();

        let now = utc("2026-12-07T23:26:00Z");
        let period_id = period_id_utc(now);
        let paths = [prior.as_path(), current.as_path(), missing.as_path()];

        let mut snap = read_budget_snapshot(&paths, &period_id);
        snap.verified_provider_balance_cu = Some(2967.0);
        assert_eq!(snap.period_id, "2026-12");
        assert_eq!(snap.budget_label, "fleet_watch_planning_budget");
        assert!((snap.used_cu - 5.0).abs() < 1e-6);
        assert_eq!(snap.active_runtimes, 0);
        assert!(!snap.coverage_complete);
        assert_eq!(snap.sources_included.len(), 1);
        assert_eq!(snap.sources_missing_or_unreadable.len(), 1);
        assert_eq!(snap.sources_out_of_period.len(), 1);

        let report = evaluate_colab_pacing_snapshot(&snap, &ColabPacingConfig::default(), now);
        assert_eq!(report.budget_label, "fleet_watch_planning_budget");
        assert_eq!(report.period_id, "2026-12");
        assert_eq!(report.verified_provider_balance_cu, Some(2967.0));
        assert!((report.used_cu - 5.0).abs() < 1e-6);
        assert!(!report.coverage_complete);
        assert!(!report.dispatch_recommended);
        assert!(report.recommended_action.contains("suppressed"));
        assert!(!report.recommended_action.contains("offload"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restoring_missing_ledger_restores_total_coverage_and_dispatch_recommendation() {
        let dir = std::env::temp_dir().join("fw-colab-budget-restored-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let prior = dir.join("prior.json");
        let current_a = dir.join("current_a.json");
        let current_b = dir.join("current_b.json");

        fs::write(
            &prior,
            r#"{"period_id": "2026-11", "spent": 40.0, "active": null}"#,
        )
        .unwrap();
        fs::write(
            &current_a,
            r#"{"period_id": "2026-12", "spent": 5.0, "active": null}"#,
        )
        .unwrap();
        fs::write(
            &current_b,
            r#"{"period_id": "2026-12", "spent": 2.0, "active": {"id": "t4", "committed_cu": 0.0}}"#,
        )
            .unwrap();

        let now = utc("2026-12-07T23:26:00Z");
        let period_id = period_id_utc(now);
        let paths = [prior.as_path(), current_a.as_path(), current_b.as_path()];

        let snap = read_budget_snapshot(&paths, &period_id);
        assert!((snap.used_cu - 7.0).abs() < 1e-6);
        assert_eq!(snap.committed_cu, 0.0);
        assert_eq!(snap.active_runtimes, 1);
        assert!(snap.coverage_complete);
        assert!(snap.commitment_coverage_complete);
        assert_eq!(snap.sources_included.len(), 2);
        assert!(snap.sources_missing_or_unreadable.is_empty());
        assert_eq!(snap.sources_out_of_period.len(), 1);

        let report = evaluate_colab_pacing_snapshot(&snap, &ColabPacingConfig::default(), now);
        assert!((report.used_cu - 7.0).abs() < 1e-6);
        assert_eq!(report.available_headroom_cu, Some(2967.0));
        assert!(report.coverage_complete);
        assert!(report.commitment_coverage_complete);
        assert_eq!(report.pace_level, ColabPaceLevel::UnderPace);
        assert!(report.dispatch_recommended);
        assert!(report.recommended_action.contains("Under pace"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn undated_and_unreadable_ledgers_are_excluded_and_mark_coverage_incomplete() {
        let dir = std::env::temp_dir().join("fw-colab-budget-undated-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let valid = dir.join("valid.json");
        let undated = dir.join("undated.json");
        let unreadable = dir.join("unreadable.json");

        fs::write(
            &valid,
            r#"{"period_id": "2026-12", "spent": 3.5, "active": null}"#,
        )
        .unwrap();
        fs::write(&undated, r#"{"spent": 12.0, "active": {"id": "t4"}}"#).unwrap();
        fs::write(&unreadable, b"{not valid json").unwrap();

        let now = utc("2026-12-07T23:26:00Z");
        let period_id = period_id_utc(now);
        let paths = [valid.as_path(), undated.as_path(), unreadable.as_path()];

        let snap = read_budget_snapshot(&paths, &period_id);
        assert!((snap.used_cu - 3.5).abs() < 1e-6);
        assert_eq!(snap.active_runtimes, 0);
        assert!(!snap.coverage_complete);
        assert_eq!(snap.sources_included.len(), 1);
        assert_eq!(snap.sources_missing_or_unreadable.len(), 2);

        let report = evaluate_colab_pacing_snapshot(&snap, &ColabPacingConfig::default(), now);
        assert!((report.used_cu - 3.5).abs() < 1e-6);
        assert!(!report.coverage_complete);
        assert!(!report.dispatch_recommended);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn active_commitment_reduces_headroom_without_changing_settled_spend() {
        let dir = std::env::temp_dir().join("fw-colab-commitment-netting-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ledger = dir.join("budget.json");
        fs::write(
            &ledger,
            r#"{"period_id":"2026-12","spent":0.0,"active":{"id":"t4","committed_cu":0.8}}"#,
        )
        .unwrap();

        let now = utc("2026-12-31T23:00:00Z");
        let snapshot = read_budget_snapshot(&[ledger.as_path()], &period_id_utc(now));
        let config = ColabPacingConfig {
            monthly_banked_cu: 1.0,
            per_session_cap_cu: 50.0,
        };
        let report = evaluate_colab_pacing_snapshot(&snapshot, &config, now);

        assert_eq!(report.used_cu, 0.0);
        assert_eq!(report.committed_cu, 0.8);
        assert_eq!(report.available_headroom_cu, Some(0.2));
        assert_eq!(report.remaining_after_commitments_cu, Some(0.2));
        assert!(report.commitment_coverage_complete);
        assert!(0.5 > report.available_headroom_cu.unwrap());

        let _ = fs::remove_dir_all(&dir);
    }

    fn snapshot_with(used_cu: f64, committed_cu: f64) -> ColabBudgetSnapshot {
        ColabBudgetSnapshot {
            period_id: "2026-04".to_owned(),
            budget_label: BUDGET_LABEL,
            used_cu,
            committed_cu,
            active_runtimes: usize::from(committed_cu > 0.0),
            sources_included: Vec::new(),
            sources_missing_or_unreadable: Vec::new(),
            sources_out_of_period: Vec::new(),
            coverage_complete: true,
            commitment_coverage_complete: true,
            verified_provider_balance_cu: None,
        }
    }

    #[test]
    fn active_commitments_count_toward_monthly_cap() {
        let cfg = ColabPacingConfig {
            monthly_banked_cu: 1000.0,
            per_session_cap_cu: 50.0,
        };
        let now = utc("2026-04-29T00:00:00Z");
        let eval = |used, committed| {
            evaluate_colab_pacing_snapshot(&snapshot_with(used, committed), &cfg, now)
        };

        // Settled spend alone is under pace, so only the reservation can hold dispatch.
        let settled = eval(900.0, 0.0);
        assert_eq!(settled.pace_level, ColabPaceLevel::UnderPace);
        assert!(settled.dispatch_recommended);

        let below = eval(900.0, 79.0);
        assert_eq!(below.pace_level, ColabPaceLevel::UnderPace);
        assert!(below.dispatch_recommended);

        for committed in [80.0, 90.0] {
            let held = eval(900.0, committed);
            assert_eq!(held.pace_level, ColabPaceLevel::AtCap, "{committed}");
            assert!(!held.dispatch_recommended, "{committed}");
            assert!(held.available_headroom_cu.unwrap() > 0.0);
            assert!(held.recommended_action.contains("active commitments"));
            // Reservations never masquerade as settled spend.
            assert_eq!(held.used_cu, 900.0);
            assert_eq!(held.used_pct, 90.0);
            assert_eq!(held.gap_pts, settled.gap_pts);
        }

        let spent = eval(980.0, 5.0);
        assert_eq!(spent.pace_level, ColabPaceLevel::AtCap);
        assert!(spent.recommended_action.contains("next monthly CU reset"));
    }

    #[test]
    fn concurrent_lease_ledgers_sum_toward_monthly_cap() {
        let dir = std::env::temp_dir().join("fw-colab-concurrent-lease-cap-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let paths = [dir.join("a.json"), dir.join("b.json")];
        for path in &paths {
            fs::write(
                path,
                r#"{"period_id":"2026-04","spent":450.0,"active":{"committed_cu":40.0}}"#,
            )
            .unwrap();
        }
        let cfg = ColabPacingConfig {
            monthly_banked_cu: 1000.0,
            per_session_cap_cu: 50.0,
        };
        let eval = |refs: &[&Path]| {
            let snapshot = read_budget_snapshot(refs, "2026-04");
            evaluate_colab_pacing_snapshot(&snapshot, &cfg, utc("2026-04-29T00:00:00Z"))
        };
        assert!(eval(&[paths[0].as_path()]).dispatch_recommended);
        let both = eval(&[paths[0].as_path(), paths[1].as_path()]);
        assert_eq!(both.committed_cu, 80.0);
        assert_eq!(both.pace_level, ColabPaceLevel::AtCap);
        assert!(!both.dispatch_recommended);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn settled_spend_replaces_active_commitment_without_double_counting() {
        let dir = std::env::temp_dir().join("fw-colab-commitment-settlement-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ledger = dir.join("budget.json");
        fs::write(
            &ledger,
            r#"{"period_id":"2026-12","spent":0.6,"active":null}"#,
        )
        .unwrap();

        let now = utc("2026-12-31T23:00:00Z");
        let snapshot = read_budget_snapshot(&[ledger.as_path()], &period_id_utc(now));
        let config = ColabPacingConfig {
            monthly_banked_cu: 1.0,
            per_session_cap_cu: 50.0,
        };
        let report = evaluate_colab_pacing_snapshot(&snapshot, &config, now);

        assert_eq!(report.used_cu, 0.6);
        assert_eq!(report.committed_cu, 0.0);
        assert_eq!(report.available_headroom_cu, Some(0.4));
        assert_eq!(report.remaining_after_commitments_cu, Some(0.4));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn active_entry_without_valid_commitment_makes_headroom_unknown() {
        let dir = std::env::temp_dir().join("fw-colab-commitment-unknown-test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let ledger = dir.join("budget.json");
        fs::write(
            &ledger,
            r#"{"period_id":"2026-12","spent":0.0,"active":{"id":"t4"}}"#,
        )
        .unwrap();

        let now = utc("2026-12-31T23:00:00Z");
        let snapshot = read_budget_snapshot(&[ledger.as_path()], &period_id_utc(now));
        let config = ColabPacingConfig {
            monthly_banked_cu: 1.0,
            per_session_cap_cu: 50.0,
        };
        let report = evaluate_colab_pacing_snapshot(&snapshot, &config, now);

        assert!(!report.commitment_coverage_complete);
        assert_eq!(report.available_headroom_cu, None);
        assert_eq!(report.remaining_after_commitments_cu, None);
        assert!(!report.dispatch_recommended);
        assert!(report.recommended_action.contains("until reconciliation"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn active_commitment_requires_a_finite_nonnegative_number() {
        for active in [
            serde_json::json!({}),
            serde_json::json!({"committed_cu": null}),
            serde_json::json!({"committed_cu": -0.1}),
        ] {
            assert_eq!(active_commitment_cu(&active), None);
        }
        assert_eq!(
            active_commitment_cu(&serde_json::json!({"reserved_cu": 0.0})),
            Some(0.0)
        );
    }

    #[test]
    fn default_budget_paths_includes_all_warm_profiles_without_duplicates() {
        let paths = default_budget_paths();
        let unique: std::collections::HashSet<&PathBuf> = paths.iter().collect();
        assert_eq!(unique.len(), paths.len());
        assert_eq!(paths.len(), COLAB_WARM_DIRS.len());

        for expected_dir in COLAB_WARM_DIRS {
            assert!(
                paths.iter().any(|p| {
                    p.file_name().and_then(|n| n.to_str()) == Some("budget.json")
                        && p.parent()
                            .and_then(|d| d.file_name())
                            .and_then(|n| n.to_str())
                            == Some(expected_dir)
                }),
                "missing expected Colab warm profile budget path for {expected_dir}"
            );
        }
    }

    #[test]
    fn abliterated_warm_profiles_counted_without_double_counting_or_missing_crash() {
        let fw_dir = std::env::temp_dir().join("fw-colab-abliterated-warm-test");
        let _ = fs::remove_dir_all(&fw_dir);
        fs::create_dir_all(&fw_dir).unwrap();

        let a100_dir = fw_dir.join("qwen4-abliterated-colab-a100-warm");
        let h100_dir = fw_dir.join("qwen4-abliterated-colab-h100-warm");
        let g4_dir = fw_dir.join("qwen4-abliterated-colab-g4-warm");
        fs::create_dir_all(&a100_dir).unwrap();
        fs::create_dir_all(&h100_dir).unwrap();
        fs::create_dir_all(&g4_dir).unwrap();

        fs::write(
            a100_dir.join("budget.json"),
            r#"{"period_id":"2026-12","spent":1.25,"active":{"id":"a100","committed_cu":0.5}}"#,
        )
        .unwrap();
        fs::write(
            h100_dir.join("budget.json"),
            r#"{"period_id":"2026-12","spent":2.5,"active":null}"#,
        )
        .unwrap();
        // g4_dir has no budget.json, and l4/t4 directories do not exist at all.

        let paths = default_budget_paths_in(&fw_dir);
        let unique: std::collections::HashSet<&PathBuf> = paths.iter().collect();
        assert_eq!(unique.len(), COLAB_WARM_DIRS.len());

        let report = evaluate_colab_pacing_from_paths(Some(&paths), utc("2026-12-07T23:26:00Z"));
        assert!((report.used_cu - 3.75).abs() < 1e-6);
        assert!((report.committed_cu - 0.5).abs() < 1e-6);
        assert_eq!(report.active_runtimes, 1);

        let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let snap = read_budget_snapshot(&refs, "2026-12");
        assert!((snap.used_cu - 3.75).abs() < 1e-6);
        assert!((snap.committed_cu - 0.5).abs() < 1e-6);
        assert_eq!(snap.active_runtimes, 1);
        assert_eq!(snap.sources_included.len(), 2);
        assert_eq!(
            snap.sources_missing_or_unreadable.len(),
            COLAB_WARM_DIRS.len() - 2
        );

        let _ = fs::remove_dir_all(&fw_dir);
    }
}
