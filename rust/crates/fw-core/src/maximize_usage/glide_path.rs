//! Lever 2: weekly glide path.
use super::*;

// ---------------------------------------------------------------------------
// Lever 2: weekly_glide_path
// ---------------------------------------------------------------------------

pub(super) fn evaluate_weekly_glide_path(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
    provider: &str,
) -> LeverEvaluation {
    let cfg = &config.weekly_glide_path;
    if !cfg.enabled {
        return disabled_eval(LeverId::WeeklyGlidePath, "Weekly glide path");
    }
    if let Err(reason) = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s) {
        return unknown_eval(
            LeverId::WeeklyGlidePath,
            reason,
            "Weekly glide path is unknown because clock or telemetry age settings are invalid."
                .to_owned(),
        );
    }
    if ![
        cfg.catch_up_gap_pct,
        cfg.step_down_gap_pct,
        cfg.hold_gap_pct,
        cfg.hold_used_pct,
    ]
    .into_iter()
    .all(f64::is_finite)
        || !(0.0 < cfg.hold_used_pct && cfg.hold_used_pct <= 100.0)
        || !(cfg.catch_up_gap_pct < cfg.step_down_gap_pct
            && cfg.step_down_gap_pct < cfg.hold_gap_pct)
    {
        return unknown_eval(
            LeverId::WeeklyGlidePath,
            "invalid_config",
            "Weekly glide path is unknown because its gap or hold thresholds are invalid."
                .to_owned(),
        );
    }

    let Some(weekly) = snapshot.weekly.as_ref() else {
        return unknown_eval(
            LeverId::WeeklyGlidePath,
            "weekly_telemetry_missing",
            format!(
                "Weekly glide path for {provider} is unknown because weekly telemetry is missing (never treated as 0%)."
            ),
        );
    };

    let valid = match validate_window(weekly, snapshot.now_epoch_s, config.max_telemetry_age_s) {
        Ok(v) => v,
        Err(reason) => {
            return unknown_eval(
                LeverId::WeeklyGlidePath,
                reason,
                format!(
                    "Weekly glide path for {provider} is unknown because weekly telemetry is stale or invalid ({reason})."
                ),
            );
        }
    };

    let Some(elapsed_pct) = valid.elapsed_pct else {
        return unknown_eval(
            LeverId::WeeklyGlidePath,
            "weekly_elapsed_unknown",
            format!(
                "Weekly glide path for {provider} is unknown because elapsed week percentage cannot be derived."
            ),
        );
    };

    // Exact glide-path gap: used_pct - elapsed_pct (negative = under pace, positive = over pace).
    let gap_pct = round_1(valid.used_pct - elapsed_pct);

    let (posture, status, reason, model_tier, effort, streams, guidance) = if valid.used_pct
        >= cfg.hold_used_pct
        || gap_pct >= cfg.hold_gap_pct
    {
        (
            GlidePathPosture::Hold,
            LeverStatus::Hold,
            "weekly_hold",
            ModelTierHint::Pause,
            EffortHint::Pause,
            StreamScalingHint::HoldNewWork,
            format!(
                "Weekly glide path for {provider}: HOLD ({:.1}% used vs {:.1}% elapsed, gap {:+.1} pts) — pause new non-essential work until pace recovers or weekly reset.",
                valid.used_pct, elapsed_pct, gap_pct
            ),
        )
    } else if gap_pct > cfg.step_down_gap_pct {
        (
            GlidePathPosture::StepDown,
            LeverStatus::Actionable,
            "weekly_over_pace",
            ModelTierHint::Lighter,
            EffortHint::Low,
            StreamScalingHint::ScaleDown,
            format!(
                "Weekly glide path for {provider}: STEP DOWN ({:.1}% used vs {:.1}% elapsed, gap {:+.1} pts over pace) — use lighter models, lower effort, and fewer parallel streams.",
                valid.used_pct, elapsed_pct, gap_pct
            ),
        )
    } else if gap_pct <= cfg.catch_up_gap_pct {
        (
            GlidePathPosture::CatchUp,
            LeverStatus::Actionable,
            "weekly_under_pace",
            ModelTierHint::Higher,
            EffortHint::High,
            StreamScalingHint::ScaleUp,
            format!(
                "Weekly glide path for {provider}: CATCH UP ({:.1}% used vs {:.1}% elapsed, gap {:+.1} pts under pace) — scale up model tier, reasoning effort, \
                or parallel streams to utilize paid weekly headroom.",
                valid.used_pct, elapsed_pct, gap_pct
            ),
        )
    } else {
        (
            GlidePathPosture::Even,
            LeverStatus::NoActionNeeded,
            "weekly_on_pace",
            ModelTierHint::Balanced,
            EffortHint::Medium,
            StreamScalingHint::Maintain,
            format!(
                "Weekly glide path for {provider}: EVEN ({:.1}% used vs {:.1}% elapsed, gap {:+.1} pts) — maintain current model tier, effort, and stream concurrency.",
                valid.used_pct, elapsed_pct, gap_pct
            ),
        )
    };

    LeverEvaluation {
        lever: LeverId::WeeklyGlidePath,
        enabled: true,
        status,
        reason: Some(reason.to_owned()),
        guidance,
        action: LeverAction::WeeklyGlidePath {
            posture,
            used_pct: valid.used_pct,
            elapsed_pct,
            gap_pct,
            model_tier,
            effort,
            streams,
        },
    }
}
