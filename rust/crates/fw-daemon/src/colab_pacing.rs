//! Colab Compute Unit (CLB) monthly pacing calculator for `fw-daemon`.
//!
//! Tracks settled Compute Units (CUs) across local Colab warm-server budget
//! files against the monthly banked CU allowance so Fleet Watch can surface
//! `under_pace` / `catch_up` headroom alongside Claude, Codex, and Gemini.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, NaiveDate, Timelike, Utc};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::fs;

pub const DEFAULT_MONTHLY_BANKED_CU: f64 = 2974.0;
pub const AT_CAP_PCT: f64 = 98.0;
pub const BUDGET_LABEL: &str = "fleet_watch_planning_budget";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ColabPaceLevel {
    Unavailable,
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
            per_session_cap_cu: 50.0,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
struct BudgetFile {
    spent: f64,
    daily_date: Option<NaiveDate>,
    daily_spent: Option<f64>,
    #[serde(default)]
    active: Option<serde_json::Value>,
    #[serde(default, alias = "period")]
    period_id: Option<String>,
}

/// Period-scoped snapshot of Fleet Watch's local Colab planning budget ledgers.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ColabBudgetSnapshot {
    pub daily_used_cu: Option<f64>,
    pub sources_unknown_commitment: Vec<String>,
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
    pub ok: bool,
    pub balance_source: &'static str,
    pub total_cu: f64,
    pub available_cu: Option<f64>,
    pub daily_used_cu: Option<f64>,
    pub daily_used_pct: Option<f64>,
    pub day_elapsed_pct: f64,
    pub sources_out_of_period: Vec<String>,
    pub sources_unknown_commitment: Vec<String>,
    pub provider: &'static str,
    pub period_id: String,
    pub budget_label: &'static str,
    pub banked_cu: f64,
    pub used_cu: Option<f64>,
    pub remaining_cu: Option<f64>,
    pub committed_cu: Option<f64>,
    pub remaining_after_commitments_cu: Option<f64>,
    pub available_headroom_cu: Option<f64>,
    pub used_pct: Option<f64>,
    pub month_elapsed_pct: f64,
    pub gap_pts: Option<f64>,
    pub days_remaining: f64,
    pub daily_target_cu: Option<f64>,
    pub active_runtimes: Option<usize>,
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

const COLAB_WARM_DIRS: [&str; 12] = [
    "qwen4-colab-warm",
    "qwen4-colab-l4-warm",
    "qwen4-colab-a100-warm",
    "qwen4-colab-t4-warm",
    "qwen4-colab-h100-warm",
    "qwen4-colab-g4-warm",
    "qwen-colab-t4-warm",
    "qwen4-abliterated-colab-a100-warm",
    "qwen4-abliterated-colab-l4-warm",
    "qwen4-abliterated-colab-t4-warm",
    "qwen4-abliterated-colab-h100-warm",
    "qwen4-abliterated-colab-g4-warm",
];

/// Enumerate expected Colab warm-server `budget.json` paths inside a `.fleet-watch` root.
pub fn default_budget_paths_in(fw_dir: &Path) -> Vec<PathBuf> {
    if fw_dir.as_os_str().is_empty() {
        return Vec::new();
    }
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

/// Installed profiles require a ledger. An absent optional profile is not a failed read.
pub(crate) fn pacing_for_routes(
    fw_dir: Option<&Path>,
    daemon_dir: Option<&Path>,
    explicit: Option<&[PathBuf]>,
    now: DateTime<Utc>,
) -> serde_json::Value {
    let defaults;
    let paths = match explicit {
        Some(paths) => paths,
        None => {
            defaults = fw_dir
                .map_or_else(default_budget_paths, default_budget_paths_in)
                .into_iter()
                .filter(|path| {
                    crate::storage::verify_parent_no_reparse(path).is_err()
                        || !matches!(std::fs::symlink_metadata(path.parent().unwrap()),
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                })
                .collect::<Vec<_>>();
            &defaults
        }
    };
    let refs: Vec<_> = paths.iter().map(PathBuf::as_path).collect();
    let mut snapshot = read_budget_snapshot(&refs, now);
    if let Some(dir) = daemon_dir {
        match read_balance(dir, now) {
            Ok(balance) => snapshot.verified_provider_balance_cu = balance,
            Err(()) => {
                snapshot
                    .sources_missing_or_unreadable
                    .push(crate::colab_keepwarm::COLAB_BALANCE_FILE_NAME.into());
                snapshot.coverage_complete = false;
            }
        }
    }
    serde_json::json!(evaluate_colab_pacing_snapshot(
        &snapshot,
        &ColabPacingConfig::default(),
        now
    ))
}

// Require a balance when reading from daemon storage. A broken primary
// reading must not silently fall back to a potentially older copy.
fn read_balance(dir: &Path, now: DateTime<Utc>) -> Result<Option<f64>, ()> {
    for root in [Some(dir), dir.parent()].into_iter().flatten() {
        if root.as_os_str().is_empty() {
            return Err(());
        }
        let path = root.join(crate::colab_keepwarm::COLAB_BALANCE_FILE_NAME);
        crate::storage::verify_parent_no_reparse(&path).map_err(|_| ())?;
        if !crate::storage::regular_exists_no_follow(&path).map_err(|_| ())? {
            continue;
        }
        let value = crate::live_routes::read_bounded_json_object(
            &path,
            crate::live_routes::MAX_COLAB_PROFILE_FILE_BYTES,
            16,
        )
        .ok_or(())?;
        if let Some(stamp) = value.get("as_of_utc") {
            let timestamp = DateTime::parse_from_rfc3339(stamp.as_str().ok_or(())?)
                .map_err(|_| ())?
                .with_timezone(&Utc);
            if timestamp > now || period_id_utc(timestamp) != period_id_utc(now) {
                return Err(());
            }
        }
        return value
            .get("balance_cu")
            .or_else(|| value.get("verified_provider_balance_cu"))
            .and_then(|v| v.as_f64())
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map(Some)
            .ok_or(());
    }
    Err(())
}

fn read_ledger(path: &Path, today: NaiveDate) -> Option<BudgetFile> {
    let value = crate::live_routes::read_bounded_json_object(
        path,
        crate::live_routes::MAX_COLAB_PROFILE_FILE_BYTES,
        16,
    )?;
    if let Some(date) = value.get("daily_date").and_then(|v| v.as_str())
        && (date.len() != 10 || !date.is_ascii())
    {
        return None;
    }
    let parsed: BudgetFile = serde_json::from_value(value).ok()?;
    let period = parsed.period_id.as_deref()?;
    if period.len() != 7 || period.starts_with("0000") {
        return None;
    }
    let start = NaiveDate::parse_from_str(&format!("{period}-01"), "%Y-%m-%d").ok()?;
    if start > today
        || start.format("%Y-%m").to_string() != period
        || !parsed.spent.is_finite()
        || parsed.spent < 0.0
        || parsed.active.as_ref().is_some_and(|a| !a.is_object())
        || parsed
            .daily_date
            .is_some_and(|date| date > today || date.with_day(1) != Some(start))
        || parsed
            .daily_spent
            .is_some_and(|v| !v.is_finite() || v < 0.0 || v > parsed.spent)
    {
        return None;
    }
    Some(parsed)
}

/// Track verified subtotals separately from eligibility for a complete report.
pub fn read_budget_snapshot(paths: &[&Path], now: DateTime<Utc>) -> ColabBudgetSnapshot {
    let period_id = period_id_utc(now);
    let mut used_cu = 0.0_f64;
    let mut daily_used_cu = Some(0.0);
    let mut committed_cu = 0.0_f64;
    let mut active_runtimes = 0;
    let mut sources_unknown_commitment = Vec::new();
    let mut stale_active = false;
    let mut sources_included = Vec::new();
    let mut sources_missing_or_unreadable = Vec::new();
    let mut sources_out_of_period = Vec::new();

    for (index, path) in paths.iter().enumerate() {
        // Diagnostics are returned to remote clients. Do not expose host paths.
        let label = path
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            .filter(|n| COLAB_WARM_DIRS.contains(n))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("ledger-{}", index + 1));
        let Some(parsed) = read_ledger(path, now.date_naive()) else {
            sources_missing_or_unreadable.push(label);
            continue;
        };
        if parsed.period_id.as_ref() != Some(&period_id) {
            if parsed.active.is_some() {
                stale_active = true;
                sources_unknown_commitment.push(label.clone());
            }
            sources_out_of_period.push(label);
            continue;
        }
        let total = used_cu + parsed.spent;
        if !total.is_finite() {
            sources_missing_or_unreadable.push(label);
            continue;
        }
        used_cu = total;
        daily_used_cu = match (daily_used_cu, parsed.daily_date, parsed.daily_spent) {
            (Some(sum), Some(date), Some(delta)) => Some(if date == now.date_naive() {
                sum + delta
            } else {
                sum
            }),
            _ => None,
        };
        if let Some(active) = parsed.active.as_ref() {
            active_runtimes += 1;
            match active_commitment_cu(active)
                .map(|n| committed_cu + n)
                .filter(|n| n.is_finite())
            {
                Some(total) => committed_cu = total,
                None => sources_unknown_commitment.push(label.clone()),
            }
        }
        sources_included.push(label);
    }
    let coverage_complete =
        !stale_active && !sources_included.is_empty() && sources_missing_or_unreadable.is_empty();
    ColabBudgetSnapshot {
        period_id,
        budget_label: BUDGET_LABEL,
        used_cu,
        daily_used_cu: daily_used_cu.filter(|_| coverage_complete),
        committed_cu,
        active_runtimes,
        sources_included,
        sources_missing_or_unreadable,
        sources_out_of_period,
        coverage_complete,
        commitment_coverage_complete: coverage_complete && sources_unknown_commitment.is_empty(),
        sources_unknown_commitment,
        verified_provider_balance_cu: None,
    }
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
        daily_used_cu: None,
        sources_unknown_commitment: Vec::new(),
        committed_cu: 0.0,
        active_runtimes,
        sources_included: Vec::new(),
        sources_missing_or_unreadable: Vec::new(),
        sources_out_of_period: Vec::new(),
        coverage_complete: true,
        commitment_coverage_complete: active_runtimes == 0,
        verified_provider_balance_cu: None,
    };
    evaluate_colab_pacing_snapshot(&snapshot, config, now)
}

/// Compute monthly CLB pacing report at `now` from a period-aware `ColabBudgetSnapshot`.
///
/// Incomplete subtotals stay internal and never authorize dispatch.
pub fn evaluate_colab_pacing_snapshot(
    snapshot: &ColabBudgetSnapshot,
    config: &ColabPacingConfig,
    now: DateTime<Utc>,
) -> ColabPacingReport {
    let banked = config.monthly_banked_cu;
    let used = snapshot.used_cu;
    let committed = snapshot.committed_cu;
    let complete = snapshot.coverage_complete
        && snapshot.period_id == period_id_utc(now)
        && used.is_finite()
        && used >= 0.0
        && banked.is_finite()
        && banked >= 0.0;
    let ok = complete
        && snapshot.commitment_coverage_complete
        && committed.is_finite()
        && committed >= 0.0;
    let remaining = (banked - used).max(0.0);
    let balance = snapshot.verified_provider_balance_cu;
    let planning_remaining = (balance.unwrap_or(remaining).min(remaining) - committed).max(0.0);
    let available_headroom = ok.then_some(planning_remaining);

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

    let pace_level = if !ok {
        ColabPaceLevel::Unavailable
    } else if used_pct >= AT_CAP_PCT || banked <= 0.0 {
        ColabPaceLevel::AtCap
    } else if gap_pts <= -3.0 {
        ColabPaceLevel::UnderPace
    } else if gap_pts <= 3.0 {
        ColabPaceLevel::OnPace
    } else {
        ColabPaceLevel::OverPace
    };

    let (dispatch_recommended, recommended_action) = if !ok {
        (
            false,
            "Colab accounting unavailable. Dispatch suppressed until reconciliation.".to_owned(),
        )
    } else if available_headroom.is_some_and(|headroom| headroom <= 0.0) {
        (
            false,
            "No Colab planning headroom remains after active commitments; hold dispatch until reconciliation or settlement.".to_owned(),
        )
    } else {
        match pace_level {
            ColabPaceLevel::Unavailable => unreachable!(),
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

    let daily = snapshot.daily_used_cu.filter(|_| complete);
    ColabPacingReport {
        ok,
        total_cu: round2(banked),
        available_cu: balance.or_else(|| complete.then_some(round2(remaining))),
        balance_source: if balance.is_some() {
            "colab_balance_json"
        } else if complete {
            "local_budget_ledgers"
        } else {
            "unavailable"
        },
        sources_out_of_period: snapshot.sources_out_of_period.clone(),
        sources_unknown_commitment: snapshot.sources_unknown_commitment.clone(),
        daily_used_cu: daily.map(round2),
        daily_used_pct: daily
            .filter(|_| ok && daily_target_cu > 0.0)
            .map(|n| n / daily_target_cu * 100.0)
            .filter(|v| v.is_finite())
            .map(round2),
        day_elapsed_pct: round2(secs_into_day / 864.0),
        provider: "colab",
        period_id: snapshot.period_id.clone(),
        budget_label: snapshot.budget_label,
        banked_cu: round2(banked),
        used_cu: complete.then_some(round2(used)),
        remaining_cu: complete.then_some(round2(remaining)),
        committed_cu: ok.then_some(round2(committed)),
        remaining_after_commitments_cu: available_headroom.map(round2),
        available_headroom_cu: available_headroom.map(round2),
        used_pct: complete.then_some(round2(used_pct)),
        month_elapsed_pct: round2(month_elapsed_pct),
        gap_pts: complete.then_some(round2(gap_pts)),
        days_remaining: round2(days_remaining),
        daily_target_cu: ok.then_some(round2(daily_target_cu)),
        active_runtimes: complete.then_some(snapshot.active_runtimes),
        pace_level,
        dispatch_recommended,
        coverage_complete: complete,
        commitment_coverage_complete: ok,
        sources_included: snapshot.sources_included.clone(),
        sources_missing_or_unreadable: snapshot.sources_missing_or_unreadable.clone(),
        verified_provider_balance_cu: snapshot.verified_provider_balance_cu,
        recommended_action,
        as_of_utc: now.to_rfc3339(),
    }
}

fn active_commitment_cu(active: &serde_json::Value) -> Option<f64> {
    let amount = active
        .get("committed_cu")
        .or_else(|| active.get("reserved_cu"))?
        .as_f64()?;
    if let Some(reserved) = active.get("reserved_cu")
        && reserved.as_f64()? != amount
    {
        return None;
    }
    (amount.is_finite() && amount >= 0.0).then_some(amount)
}

fn round2(v: f64) -> f64 {
    if v.abs() <= f64::MAX / 100.0 {
        (v * 100.0).round() / 100.0
    } else {
        v
    }
}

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
        let report = evaluate_colab_pacing(1.58, 0, &cfg, utc("2026-12-07T23:26:00Z"));
        assert_eq!(report.pace_level, ColabPaceLevel::UnderPace);
        assert!(report.gap_pts.unwrap() < -20.0);
        assert!(report.daily_target_cu.unwrap() > 120.0 && report.daily_target_cu.unwrap() < 130.0);
        assert_eq!(report.remaining_cu, Some(2972.42));
    }

    #[test]
    fn active_count_alone_cannot_authorize_dispatch() {
        let report = evaluate_colab_pacing(
            0.0,
            1,
            &ColabPacingConfig::default(),
            utc("2026-04-16T00:00:00Z"),
        );
        assert_eq!(report.active_runtimes, Some(1));
        assert!(!report.ok && !report.dispatch_recommended);
        assert_eq!(report.committed_cu, None);
    }

    #[test]
    fn mid_month_matching_usage_reports_on_pace() {
        let cfg = ColabPacingConfig {
            monthly_banked_cu: 1000.0,
            per_session_cap_cu: 50.0,
        };
        // Mid-point of 30-day April = 50% elapsed
        let report = evaluate_colab_pacing(505.0, 0, &cfg, utc("2026-04-16T00:00:00Z"));
        assert_eq!(report.pace_level, ColabPaceLevel::OnPace);
        assert_eq!(report.active_runtimes, Some(0));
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
        let paths = [prior.as_path(), current.as_path(), missing.as_path()];

        let mut snap = read_budget_snapshot(&paths, now);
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
        assert_eq!(report.used_cu, None);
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
        let paths = [prior.as_path(), current_a.as_path(), current_b.as_path()];

        let snap = read_budget_snapshot(&paths, now);
        assert!((snap.used_cu - 7.0).abs() < 1e-6);
        assert_eq!(snap.committed_cu, 0.0);
        assert_eq!(snap.active_runtimes, 1);
        assert!(snap.coverage_complete);
        assert!(snap.commitment_coverage_complete);
        assert_eq!(snap.sources_included.len(), 2);
        assert!(snap.sources_missing_or_unreadable.is_empty());
        assert_eq!(snap.sources_out_of_period.len(), 1);

        let report = evaluate_colab_pacing_snapshot(&snap, &ColabPacingConfig::default(), now);
        assert_eq!(report.used_cu, Some(7.0));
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
        let paths = [valid.as_path(), undated.as_path(), unreadable.as_path()];

        let snap = read_budget_snapshot(&paths, now);
        assert!((snap.used_cu - 3.5).abs() < 1e-6);
        assert_eq!(snap.active_runtimes, 0);
        assert!(!snap.coverage_complete);
        assert_eq!(snap.sources_included.len(), 1);
        assert_eq!(snap.sources_missing_or_unreadable.len(), 2);

        let report = evaluate_colab_pacing_snapshot(&snap, &ColabPacingConfig::default(), now);
        assert_eq!(report.used_cu, None);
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
        let snapshot = read_budget_snapshot(&[ledger.as_path()], now);
        let config = ColabPacingConfig {
            monthly_banked_cu: 1.0,
            per_session_cap_cu: 50.0,
        };
        let report = evaluate_colab_pacing_snapshot(&snapshot, &config, now);

        assert_eq!(report.used_cu, Some(0.0));
        assert_eq!(report.committed_cu, Some(0.8));
        assert_eq!(report.available_headroom_cu, Some(0.2));
        assert_eq!(report.remaining_after_commitments_cu, Some(0.2));
        assert!(report.commitment_coverage_complete);
        assert!(0.5 > report.available_headroom_cu.unwrap());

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
        let snapshot = read_budget_snapshot(&[ledger.as_path()], now);
        let config = ColabPacingConfig {
            monthly_banked_cu: 1.0,
            per_session_cap_cu: 50.0,
        };
        let report = evaluate_colab_pacing_snapshot(&snapshot, &config, now);

        assert_eq!(report.used_cu, Some(0.6));
        assert_eq!(report.committed_cu, Some(0.0));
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
        let snapshot = read_budget_snapshot(&[ledger.as_path()], now);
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
            serde_json::json!({"committed_cu": -1, "reserved_cu": 2}),
            serde_json::json!({"committed_cu": 0, "reserved_cu": 2}),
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

        let report = pacing_for_routes(Some(&fw_dir), None, None, utc("2026-12-07T23:26:00Z"));
        assert_eq!(report["ok"], false);
        assert!(report["used_cu"].is_null());
        assert_eq!(
            report["sources_missing_or_unreadable"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        let snap = read_budget_snapshot(&refs, utc("2026-12-07T23:26:00Z"));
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

#[cfg(test)]
mod accounting_tests;
