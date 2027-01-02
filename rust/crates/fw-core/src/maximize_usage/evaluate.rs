//! Plan assembly across all levers.
use super::*;

// ---------------------------------------------------------------------------
// Public Entrypoint
// ---------------------------------------------------------------------------

/// Evaluate all five Maximize Usage optimization levers deterministically.
///
/// Pure and zero-network: relies strictly on `snapshot` and `config`, returning
/// plain-English guidance and structured lever actions while preserving `unknown`
/// semantics whenever telemetry is missing, stale, expired, or invalid.
pub fn evaluate_maximize_plan(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
) -> MaximizePlan {
    let provider = provider_label(snapshot);
    let clock_ok = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s).is_ok();

    let valid_weekly = if clock_ok {
        snapshot
            .weekly
            .as_ref()
            .and_then(|w| validate_window(w, snapshot.now_epoch_s, config.max_telemetry_age_s).ok())
    } else {
        None
    };

    let parsed_5h = if !clock_ok {
        FiveHourParsed::Unknown
    } else {
        match &snapshot.five_hour {
            FiveHourWindowState::Unknown => FiveHourParsed::Unknown,
            FiveHourWindowState::Idle {
                observed_at,
                last_reset_at,
            } => {
                if validate_idle_five_hour(
                    *observed_at,
                    *last_reset_at,
                    snapshot.now_epoch_s,
                    config.max_telemetry_age_s,
                )
                .is_ok()
                {
                    FiveHourParsed::Idle
                } else {
                    FiveHourParsed::Unknown
                }
            }
            FiveHourWindowState::Active(win) => {
                match validate_window(win, snapshot.now_epoch_s, config.max_telemetry_age_s) {
                    Ok(valid) => FiveHourParsed::Active(valid),
                    Err(_) => FiveHourParsed::Unknown,
                }
            }
        }
    };

    let levers = vec![
        evaluate_window_kickoff_5h(snapshot, config, &provider, valid_weekly),
        evaluate_weekly_glide_path(snapshot, config, &provider),
        evaluate_end_of_window_burn(snapshot, config, &provider, &parsed_5h, valid_weekly),
        evaluate_cache_warmth_batching(snapshot, config),
        evaluate_cross_provider_spillover(snapshot, config, &provider, &parsed_5h),
    ];

    let enabled_count = levers.iter().filter(|l| l.enabled).count();
    let hold_count = levers
        .iter()
        .filter(|l| l.enabled && l.status == LeverStatus::Hold)
        .count();
    let actionable_count = levers
        .iter()
        .filter(|l| l.enabled && l.status == LeverStatus::Actionable)
        .count();
    let unknown_levers: Vec<LeverId> = levers
        .iter()
        .filter(|l| l.enabled && l.status == LeverStatus::Unknown)
        .map(|l| l.lever)
        .collect();

    let status = if enabled_count == 0 {
        PlanStatus::Disabled
    } else if hold_count > 0 {
        PlanStatus::Hold
    } else if actionable_count > 0 {
        PlanStatus::Actionable
    } else if !unknown_levers.is_empty() {
        PlanStatus::Unknown
    } else {
        PlanStatus::OnTrack
    };

    let guidance: Vec<String> = levers
        .iter()
        .filter(|l| l.enabled)
        .map(|l| l.guidance.clone())
        .collect();

    let unknown_suffix = if unknown_levers.is_empty() {
        String::new()
    } else {
        format!(
            " ({} lever(s) unknown due to missing/stale telemetry)",
            unknown_levers.len()
        )
    };

    let summary = match status {
        PlanStatus::Disabled => {
            format!("Maximize Usage for {provider}: all 5 levers are disabled.")
        }
        PlanStatus::Hold => format!(
            "Maximize Usage for {provider}: HOLD — {hold_count} safety hold(s), {actionable_count} optimization action(s){unknown_suffix}."
        ),
        PlanStatus::Actionable => format!(
            "Maximize Usage for {provider}: {actionable_count} optimization action(s) ready{unknown_suffix}."
        ),
        PlanStatus::Unknown => format!(
            "Maximize Usage for {provider}: telemetry unknown for {} of {enabled_count} enabled lever(s); refusing to guess 0%.",
            unknown_levers.len()
        ),
        PlanStatus::OnTrack => format!(
            "Maximize Usage for {provider}: on track across all {enabled_count} enabled lever(s)."
        ),
    };

    MaximizePlan {
        status,
        primary_provider: provider,
        summary,
        guidance,
        levers,
        unknown_levers,
    }
}
