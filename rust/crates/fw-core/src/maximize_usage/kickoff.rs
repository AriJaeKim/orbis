//! Lever 1: start a 5h window early.
use super::*;

// ---------------------------------------------------------------------------
// Lever 1: window_kickoff_5h
// ---------------------------------------------------------------------------

pub(super) fn evaluate_window_kickoff_5h(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
    provider: &str,
    valid_weekly: Option<ValidWindow>,
) -> LeverEvaluation {
    let cfg = &config.window_kickoff_5h;
    if !cfg.enabled {
        return disabled_eval(LeverId::WindowKickoff5h, "5h window kickoff");
    }
    if let Err(reason) = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s) {
        return unknown_eval(
            LeverId::WindowKickoff5h,
            reason,
            "5h window kickoff is unknown because clock or telemetry age settings are invalid."
                .to_owned(),
        );
    }
    if cfg.target_windows_per_day == 0
        || cfg.target_windows_per_day > 4
        || !cfg.weekly_hold_pct.is_finite()
        || !(0.0 < cfg.weekly_hold_pct && cfg.weekly_hold_pct <= 100.0)
    {
        return unknown_eval(
            LeverId::WindowKickoff5h,
            "invalid_config",
            "5h window kickoff is unknown because its config thresholds are invalid.".to_owned(),
        );
    }

    let Some(weekly) = valid_weekly else {
        return unknown_eval(
            LeverId::WindowKickoff5h,
            "weekly_telemetry_unknown",
            format!(
                "5h window kickoff for {provider} is unknown because weekly usage reading is missing or stale."
            ),
        );
    };
    if weekly.used_pct >= cfg.weekly_hold_pct {
        return LeverEvaluation {
            lever: LeverId::WindowKickoff5h,
            enabled: true,
            status: LeverStatus::Hold,
            reason: Some("weekly_at_reserve".to_owned()),
            guidance: format!(
                "Hold 5h kickoff for {provider}: weekly usage is already {:.1}% (at/above {:.1}% reserve).",
                weekly.used_pct, cfg.weekly_hold_pct
            ),
            action: LeverAction::HoldKickoffWeeklyReserve {
                provider: provider.to_owned(),
                weekly_used_pct: weekly.used_pct,
            },
        };
    }

    match &snapshot.five_hour {
        FiveHourWindowState::Unknown => unknown_eval(
            LeverId::WindowKickoff5h,
            "five_hour_telemetry_unknown",
            format!(
                "5h window state for {provider} is unknown; waiting for fresh telemetry before recommending a kickoff."
            ),
        ),
        FiveHourWindowState::Idle {
            observed_at,
            last_reset_at,
        } => {
            if let Err(reason) = validate_idle_five_hour(
                *observed_at,
                *last_reset_at,
                snapshot.now_epoch_s,
                config.max_telemetry_age_s,
            ) {
                return unknown_eval(
                    LeverId::WindowKickoff5h,
                    reason,
                    format!(
                        "5h idle state for {provider} is stale or invalid ({reason}); not assuming the window is reset."
                    ),
                );
            }
            let projected_reset_at = snapshot.now_epoch_s + FIVE_HOUR_WINDOW_S;
            LeverEvaluation {
                lever: LeverId::WindowKickoff5h,
                enabled: true,
                status: LeverStatus::Actionable,
                reason: Some("five_hour_window_idle".to_owned()),
                guidance: format!(
                    "5h rolling window for {provider} is idle/reset: send an early lightweight kickoff prompt now to start the 5h clock and unlock up to {} full windows/day instead of 1-2.",
                    cfg.target_windows_per_day
                ),
                action: LeverAction::KickoffFiveHourWindow {
                    provider: provider.to_owned(),
                    target_windows_per_day: cfg.target_windows_per_day,
                    projected_reset_at,
                },
            }
        }
        FiveHourWindowState::Active(win) => {
            match validate_window(win, snapshot.now_epoch_s, config.max_telemetry_age_s) {
                Ok(valid) => LeverEvaluation {
                    lever: LeverId::WindowKickoff5h,
                    enabled: true,
                    status: LeverStatus::NoActionNeeded,
                    reason: Some("five_hour_window_already_active".to_owned()),
                    guidance: format!(
                        "5h rolling window for {provider} is already active ({:.1}% used, resets in {}). No kickoff needed.",
                        valid.used_pct,
                        format_duration_short(valid.remaining_s)
                    ),
                    action: LeverAction::None,
                },
                Err(reason) => unknown_eval(
                    LeverId::WindowKickoff5h,
                    reason,
                    format!(
                        "5h window telemetry for {provider} is stale or invalid ({reason}); keeping kickoff status unknown."
                    ),
                ),
            }
        }
    }
}
