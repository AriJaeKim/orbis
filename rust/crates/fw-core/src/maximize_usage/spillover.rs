//! Lever 5: cross-provider spillover.
use super::*;

// ---------------------------------------------------------------------------
// Lever 5: cross_provider_spillover
// ---------------------------------------------------------------------------

struct MeteredCandidate {
    provider_id: String,
    label: String,
    weekly_gap_pct: f64,
    five_hour_used_pct: Option<f64>,
}

#[derive(Default)]
struct SpilloverCandidates {
    /// Under-pace metered providers, best first.
    metered: Vec<MeteredCandidate>,
    /// Ready local fallbacks as `(id, label)`, ordered by id.
    local_bonsai: Vec<(String, String)>,
    /// Secondaries skipped for unknown health or stale telemetry.
    unknown: usize,
}

pub(super) fn evaluate_cross_provider_spillover(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
    provider: &str,
    five_hour: &FiveHourParsed,
) -> LeverEvaluation {
    let cfg = &config.cross_provider_spillover;
    if !cfg.enabled {
        return disabled_eval(LeverId::CrossProviderSpillover, "Cross-provider spillover");
    }
    if let Err(reason) = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s) {
        return unknown_eval(
            LeverId::CrossProviderSpillover,
            reason,
            "Cross-provider spillover is unknown because clock or telemetry age settings are invalid."
                .to_owned(),
        );
    }
    if !spillover_config_is_valid(cfg) {
        return unknown_eval(
            LeverId::CrossProviderSpillover,
            "invalid_config",
            "Cross-provider spillover is unknown because its ceiling thresholds are invalid."
                .to_owned(),
        );
    }

    let primary_5h = match five_hour {
        FiveHourParsed::Unknown => {
            return unknown_eval(
                LeverId::CrossProviderSpillover,
                "primary_five_hour_unknown",
                format!(
                    "Cross-provider spillover is unknown because {provider}'s 5h telemetry is missing or stale (never treated as 0%)."
                ),
            );
        }
        FiveHourParsed::Idle => {
            return LeverEvaluation {
                lever: LeverId::CrossProviderSpillover,
                enabled: true,
                status: LeverStatus::NoActionNeeded,
                reason: Some("primary_five_hour_idle".to_owned()),
                guidance: format!(
                    "No spillover needed: {provider}'s 5h rolling window is currently idle."
                ),
                action: LeverAction::None,
            };
        }
        FiveHourParsed::Active(w) => *w,
    };

    if primary_5h.used_pct < cfg.primary_5h_ceiling_pct {
        return LeverEvaluation {
            lever: LeverId::CrossProviderSpillover,
            enabled: true,
            status: LeverStatus::NoActionNeeded,
            reason: Some("primary_below_spillover_ceiling".to_owned()),
            guidance: format!(
                "Keep routing to {provider}: 5h usage ({:.1}%) is below the {:.1}% spillover ceiling.",
                primary_5h.used_pct, cfg.primary_5h_ceiling_pct
            ),
            action: LeverAction::None,
        };
    }

    let SpilloverCandidates {
        metered: metered_candidates,
        local_bonsai: local_bonsai_candidates,
        unknown: unknown_secondaries,
    } = spillover_candidates(snapshot, config, provider);

    let fallback_bonsai = local_bonsai_candidates.first().map(|(id, _)| id.clone());

    if let Some(best) = metered_candidates.first() {
        let fh_note = best
            .five_hour_used_pct
            .map(|pct| format!(", 5h {pct:.1}%"))
            .unwrap_or_default();
        let bonsai_note = fallback_bonsai
            .as_deref()
            .map(|id| format!(" (local fallback '{id}' also ready)"))
            .unwrap_or_default();
        return LeverEvaluation {
            lever: LeverId::CrossProviderSpillover,
            enabled: true,
            status: LeverStatus::Actionable,
            reason: Some("spillover_to_under_pace_secondary".to_owned()),
            guidance: format!(
                "{provider} 5h usage ({:.1}%) crossed the {:.1}% ceiling: route overflow work to under-pace '{}' (weekly gap {:+.1} pts{fh_note}){bonsai_note}.",
                primary_5h.used_pct, cfg.primary_5h_ceiling_pct, best.label, best.weekly_gap_pct
            ),
            action: LeverAction::SpilloverRoute {
                primary_5h_used_pct: primary_5h.used_pct,
                ceiling_pct: round_1(cfg.primary_5h_ceiling_pct),
                target_provider: best.provider_id.clone(),
                target_is_local_bonsai: false,
                target_weekly_gap_pct: Some(best.weekly_gap_pct),
                target_5h_used_pct: best.five_hour_used_pct,
                fallback_local_bonsai: fallback_bonsai,
            },
        };
    }

    if let Some((bonsai_id, bonsai_label)) = local_bonsai_candidates.first() {
        return LeverEvaluation {
            lever: LeverId::CrossProviderSpillover,
            enabled: true,
            status: LeverStatus::Actionable,
            reason: Some("spillover_to_local_bonsai".to_owned()),
            guidance: format!(
                "{provider} 5h usage ({:.1}%) crossed the {:.1}% ceiling and no under-pace secondary subscription is eligible: route overflow work to unmetered local '{bonsai_label}'.",
                primary_5h.used_pct, cfg.primary_5h_ceiling_pct
            ),
            action: LeverAction::SpilloverRoute {
                primary_5h_used_pct: primary_5h.used_pct,
                ceiling_pct: round_1(cfg.primary_5h_ceiling_pct),
                target_provider: bonsai_id.clone(),
                target_is_local_bonsai: true,
                target_weekly_gap_pct: None,
                target_5h_used_pct: None,
                fallback_local_bonsai: None,
            },
        };
    }

    let (reason, extra) = if unknown_secondaries > 0 {
        (
            "no_eligible_spillover_target_unknown_secondaries",
            format!(
                " ({unknown_secondaries} secondary candidate(s) skipped due to unknown health or stale telemetry)"
            ),
        )
    } else {
        ("no_eligible_spillover_target", String::new())
    };
    LeverEvaluation {
        lever: LeverId::CrossProviderSpillover,
        enabled: true,
        status: LeverStatus::Hold,
        reason: Some(reason.to_owned()),
        guidance: format!(
            "{provider} 5h usage ({:.1}%) crossed the {:.1}% ceiling, but no under-pace secondary provider or local Bonsai is eligible{extra}; hold or throttle new work until reset ({}).",
            primary_5h.used_pct,
            cfg.primary_5h_ceiling_pct,
            format_duration_short(primary_5h.remaining_s)
        ),
        action: LeverAction::SpilloverHoldPrimary {
            primary_5h_used_pct: primary_5h.used_pct,
            ceiling_pct: round_1(cfg.primary_5h_ceiling_pct),
        },
    }
}

fn spillover_config_is_valid(cfg: &CrossProviderSpilloverConfig) -> bool {
    [
        cfg.primary_5h_ceiling_pct,
        cfg.secondary_max_5h_pct,
        cfg.secondary_max_weekly_gap_pct,
    ]
    .into_iter()
    .all(f64::is_finite)
        && (0.0 < cfg.primary_5h_ceiling_pct && cfg.primary_5h_ceiling_pct <= 100.0)
        && (0.0 < cfg.secondary_max_5h_pct && cfg.secondary_max_5h_pct <= 100.0)
        && (-100.0..=100.0).contains(&cfg.secondary_max_weekly_gap_pct)
}

/// Eligible spillover targets among the secondaries of `provider`.
fn spillover_candidates(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
    provider: &str,
) -> SpilloverCandidates {
    let cfg = &config.cross_provider_spillover;
    let mut metered_candidates: Vec<MeteredCandidate> = Vec::new();
    let mut local_bonsai_candidates: Vec<(String, String)> = Vec::new();
    let mut unknown_secondaries = 0usize;

    for sec in &snapshot.secondary_providers {
        let Some(sec_id) = non_empty_trimmed(Some(sec.provider_id.as_str())) else {
            continue;
        };
        if sec_id.eq_ignore_ascii_case(provider) {
            continue;
        }
        let sec_label =
            non_empty_trimmed(sec.display_name.as_deref()).unwrap_or_else(|| sec_id.clone());

        match sec.available {
            Some(false) => continue,
            None => {
                unknown_secondaries += 1;
                continue;
            }
            Some(true) => {}
        }

        if sec.is_local_bonsai {
            if cfg.allow_local_bonsai_fallback {
                local_bonsai_candidates.push((sec_id, sec_label));
            }
            continue;
        }

        // Metered secondary provider must have fresh, valid weekly telemetry proving it is under pace.
        let Some(weekly_raw) = sec.weekly.as_ref() else {
            unknown_secondaries += 1;
            continue;
        };
        let Ok(weekly_valid) =
            validate_window(weekly_raw, snapshot.now_epoch_s, config.max_telemetry_age_s)
        else {
            unknown_secondaries += 1;
            continue;
        };
        let Some(elapsed_pct) = weekly_valid.elapsed_pct else {
            unknown_secondaries += 1;
            continue;
        };
        let weekly_gap_pct = round_1(weekly_valid.used_pct - elapsed_pct);
        if weekly_valid.used_pct >= HARD_RESERVE_PCT
            || weekly_gap_pct > cfg.secondary_max_weekly_gap_pct
        {
            continue;
        }

        let five_hour_used_pct = match sec.five_hour.as_ref() {
            Some(fh_raw) => {
                let Ok(fh_valid) =
                    validate_window(fh_raw, snapshot.now_epoch_s, config.max_telemetry_age_s)
                else {
                    unknown_secondaries += 1;
                    continue;
                };
                if fh_valid.used_pct >= cfg.secondary_max_5h_pct {
                    continue;
                }
                Some(fh_valid.used_pct)
            }
            None if sec.weekly_only => None,
            None => {
                unknown_secondaries += 1;
                continue;
            }
        };

        metered_candidates.push(MeteredCandidate {
            provider_id: sec_id,
            label: sec_label,
            weekly_gap_pct,
            five_hour_used_pct,
        });
    }

    // Deterministic ranking: most under-pace weekly gap first, then lowest known 5h usage, then ID.
    metered_candidates.sort_by(|a, b| {
        a.weekly_gap_pct
            .total_cmp(&b.weekly_gap_pct)
            .then_with(|| {
                a.five_hour_used_pct
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.five_hour_used_pct.unwrap_or(f64::INFINITY))
            })
            .then_with(|| {
                a.provider_id
                    .to_ascii_lowercase()
                    .cmp(&b.provider_id.to_ascii_lowercase())
            })
    });
    local_bonsai_candidates.sort_by_key(|a| a.0.to_ascii_lowercase());
    SpilloverCandidates {
        metered: metered_candidates,
        local_bonsai: local_bonsai_candidates,
        unknown: unknown_secondaries,
    }
}
