//! Fail-closed validation shared by the levers.
use super::*;

// ---------------------------------------------------------------------------
// Internal Validation Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(super) struct ValidWindow {
    pub(super) used_pct: f64,
    pub(super) remaining_s: f64,
    pub(super) elapsed_pct: Option<f64>,
}

pub(super) fn validate_clock_and_age(now: f64, max_age_s: f64) -> Result<(), &'static str> {
    if !now.is_finite() || now < 0.0 {
        return Err("invalid_clock");
    }
    if !max_age_s.is_finite() || max_age_s < 0.0 {
        return Err("invalid_max_telemetry_age");
    }
    Ok(())
}

pub(super) fn validate_window(
    window: &WindowTelemetry,
    now: f64,
    max_age_s: f64,
) -> Result<ValidWindow, &'static str> {
    let Some(used_pct) = window
        .used_pct
        .filter(|u| u.is_finite() && (0.0..=100.0).contains(u))
    else {
        return Err("missing_or_invalid_used_pct");
    };
    let Some(observed_at) = window.observed_at.filter(|t| t.is_finite()) else {
        return Err("missing_or_invalid_observed_at");
    };
    if observed_at > now {
        return Err("future_observed_at");
    }
    if now - observed_at > max_age_s {
        return Err("stale_telemetry");
    }
    let Some(reset_at) = window.reset_at.filter(|r| r.is_finite()) else {
        return Err("missing_or_invalid_reset_at");
    };
    let remaining_s = reset_at - now;
    if !remaining_s.is_finite() || remaining_s <= 0.0 {
        return Err("window_expired");
    }

    let derived_elapsed = if let Some(minutes) = window.window_minutes {
        if !minutes.is_finite() || minutes <= 0.0 {
            return Err("invalid_window_minutes");
        }
        let length_s = minutes * 60.0;
        if !length_s.is_finite() || length_s <= 0.0 {
            return Err("invalid_window_minutes");
        }
        let opened_at = reset_at - length_s;
        if observed_at < opened_at - WINDOW_GRACE_S || remaining_s > length_s + WINDOW_GRACE_S {
            return Err("reset_out_of_window_bounds");
        }
        Some(round_1(
            (100.0 * (observed_at - opened_at) / length_s).clamp(0.0, 100.0),
        ))
    } else {
        None
    };

    let elapsed_pct = match window.elapsed_pct {
        Some(explicit) => {
            if !explicit.is_finite() || !(0.0..=100.0).contains(&explicit) {
                return Err("invalid_elapsed_pct");
            }
            Some(round_1(explicit))
        }
        None => derived_elapsed,
    };

    Ok(ValidWindow {
        used_pct: round_1(used_pct),
        remaining_s,
        elapsed_pct,
    })
}

pub(super) fn validate_idle_five_hour(
    observed_at: f64,
    last_reset_at: Option<f64>,
    now: f64,
    max_age_s: f64,
) -> Result<(), &'static str> {
    if !observed_at.is_finite() {
        return Err("invalid_observed_at");
    }
    if observed_at > now {
        return Err("future_observed_at");
    }
    if now - observed_at > max_age_s {
        return Err("stale_telemetry");
    }
    if let Some(reset_at) = last_reset_at
        && (!reset_at.is_finite() || reset_at > now)
    {
        return Err("invalid_last_reset_at");
    }
    Ok(())
}

pub(super) fn provider_label(snapshot: &MaximizeSnapshot) -> String {
    non_empty_trimmed(Some(snapshot.primary_provider.as_str()))
        .unwrap_or_else(|| "primary".to_owned())
}

pub(super) fn disabled_eval(lever: LeverId, label: &str) -> LeverEvaluation {
    LeverEvaluation {
        lever,
        enabled: false,
        status: LeverStatus::Disabled,
        reason: Some("lever_disabled".to_owned()),
        guidance: format!("{label} is disabled in Maximize Usage config."),
        action: LeverAction::Disabled,
    }
}

pub(super) fn unknown_eval(
    lever: LeverId,
    reason: &'static str,
    guidance: String,
) -> LeverEvaluation {
    LeverEvaluation {
        lever,
        enabled: true,
        status: LeverStatus::Unknown,
        reason: Some(reason.to_owned()),
        guidance,
        action: LeverAction::Unknown,
    }
}
