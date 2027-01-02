//! Lever 3: end-of-window burn.
use super::*;

// ---------------------------------------------------------------------------
// Lever 3: end_of_window_burn
// ---------------------------------------------------------------------------

pub(super) enum FiveHourParsed {
    Unknown,
    Idle,
    Active(ValidWindow),
}

pub(super) fn evaluate_end_of_window_burn(
    snapshot: &MaximizeSnapshot,
    config: &MaximizeUsageConfig,
    provider: &str,
    five_hour: &FiveHourParsed,
    valid_weekly: Option<ValidWindow>,
) -> LeverEvaluation {
    let cfg = &config.end_of_window_burn;
    if !cfg.enabled {
        return disabled_eval(LeverId::EndOfWindowBurn, "End-of-window burn");
    }
    if let Err(reason) = validate_clock_and_age(snapshot.now_epoch_s, config.max_telemetry_age_s) {
        return unknown_eval(
            LeverId::EndOfWindowBurn,
            reason,
            "End-of-window burn is unknown because clock or telemetry age settings are invalid."
                .to_owned(),
        );
    }
    if !burn_config_is_valid(cfg) {
        return unknown_eval(
            LeverId::EndOfWindowBurn,
            "invalid_config",
            "End-of-window burn is unknown because its config thresholds are invalid.".to_owned(),
        );
    }

    let ceiling = 100.0 - cfg.reserve_pct;
    let five_hour_headroom = match five_hour {
        FiveHourParsed::Active(w) => Some(round_1((ceiling - w.used_pct).max(0.0))),
        _ => None,
    };
    let weekly_headroom = valid_weekly.map(|w| round_1((ceiling - w.used_pct).max(0.0)));

    let mut triggers = Vec::new();

    if let FiveHourParsed::Active(w) = five_hour {
        let headroom = round_1((ceiling - w.used_pct).max(0.0));
        let remaining_min = w.remaining_s / 60.0;
        if remaining_min <= cfg.five_hour_remaining_max_min
            && headroom >= cfg.five_hour_min_headroom_pct
        {
            triggers.push(BurnWindowTrigger {
                window: BurnWindowKind::FiveHour,
                used_pct: w.used_pct,
                headroom_pct: headroom,
                remaining_s: round_1(w.remaining_s),
            });
        }
    }

    if let Some(w) = valid_weekly {
        let headroom = round_1((ceiling - w.used_pct).max(0.0));
        let remaining_hours = w.remaining_s / 3_600.0;
        if remaining_hours <= cfg.weekly_remaining_max_hours
            && headroom >= cfg.weekly_min_headroom_pct
        {
            triggers.push(BurnWindowTrigger {
                window: BurnWindowKind::Weekly,
                used_pct: w.used_pct,
                headroom_pct: headroom,
                remaining_s: round_1(w.remaining_s),
            });
        }
    }

    if triggers.is_empty() {
        let five_hour_known = !matches!(five_hour, FiveHourParsed::Unknown);
        let weekly_known = valid_weekly.is_some();
        if five_hour_known && weekly_known {
            return LeverEvaluation {
                lever: LeverId::EndOfWindowBurn,
                enabled: true,
                status: LeverStatus::NoActionNeeded,
                reason: Some("no_expiring_surplus".to_owned()),
                guidance: format!(
                    "No end-of-window surplus burn needed for {provider}: neither the 5h nor 7d window is near reset with excess headroom."
                ),
                action: LeverAction::None,
            };
        }
        return unknown_eval(
            LeverId::EndOfWindowBurn,
            "window_telemetry_unknown",
            format!(
                "End-of-window burn for {provider} is unknown because 5h or 7d window telemetry is missing or stale."
            ),
        );
    }

    if let Some(blocked) =
        companion_reserve_block(provider, ceiling, five_hour, valid_weekly, &triggers)
    {
        return blocked;
    }

    let effective_headroom_pct = match (five_hour_headroom, weekly_headroom) {
        (Some(h5), Some(h7)) => h5.min(h7),
        (Some(h5), None) => h5,
        (None, Some(h7)) => h7,
        (None, None) => 0.0,
    };

    let suggested_tasks = suggest_burn_tasks(
        &snapshot.queued_tasks,
        cfg.max_tasks_to_surface,
        effective_headroom_pct,
    );

    let trigger_desc: Vec<String> = triggers
        .iter()
        .map(|t| {
            let label = match t.window {
                BurnWindowKind::FiveHour => "5h",
                BurnWindowKind::Weekly => "7d",
            };
            format!(
                "{label} window has {:.1}% unused headroom with {} left",
                t.headroom_pct,
                format_duration_short(t.remaining_s)
            )
        })
        .collect();

    let task_desc = if suggested_tasks.is_empty() {
        "surface low-risk background tasks (tests, audits, docs, or safe refactors) so paid quota is not wasted.".to_owned()
    } else {
        let names: Vec<String> = suggested_tasks
            .iter()
            .map(|t| format!("{} ({})", t.id, t.title))
            .collect();
        format!("run queued low-risk tasks now: {}.", names.join(", "))
    };

    LeverEvaluation {
        lever: LeverId::EndOfWindowBurn,
        enabled: true,
        status: LeverStatus::Actionable,
        reason: Some("expiring_window_surplus".to_owned()),
        guidance: format!(
            "End-of-window burn for {provider}: {} (usable headroom {:.1}%) — {task_desc}",
            trigger_desc.join(" and "),
            effective_headroom_pct
        ),
        action: LeverAction::EndOfWindowBurn {
            triggers,
            effective_headroom_pct,
            suggested_tasks,
        },
    }
}

fn burn_config_is_valid(cfg: &EndOfWindowBurnConfig) -> bool {
    [
        cfg.reserve_pct,
        cfg.five_hour_remaining_max_min,
        cfg.five_hour_min_headroom_pct,
        cfg.weekly_remaining_max_hours,
        cfg.weekly_min_headroom_pct,
    ]
    .into_iter()
    .all(f64::is_finite)
        && (0.0..100.0).contains(&cfg.reserve_pct)
        && cfg.five_hour_remaining_max_min > 0.0
        && cfg.weekly_remaining_max_hours > 0.0
        && (0.0..=100.0).contains(&cfg.five_hour_min_headroom_pct)
        && (0.0..=100.0).contains(&cfg.weekly_min_headroom_pct)
}

/// Companion-window reserve safety checks: never burn into an unknown or already
/// exhausted companion window.
fn companion_reserve_block(
    provider: &str,
    ceiling: f64,
    five_hour: &FiveHourParsed,
    valid_weekly: Option<ValidWindow>,
    triggers: &[BurnWindowTrigger],
) -> Option<LeverEvaluation> {
    let five_hour_triggered = triggers
        .iter()
        .any(|t| matches!(t.window, BurnWindowKind::FiveHour));
    let weekly_triggered = triggers
        .iter()
        .any(|t| matches!(t.window, BurnWindowKind::Weekly));
    if five_hour_triggered {
        let Some(w) = valid_weekly else {
            return Some(unknown_eval(
                LeverId::EndOfWindowBurn,
                "weekly_telemetry_unknown",
                format!(
                    "End-of-window 5h burn for {provider} is unknown because weekly usage reading is missing or stale."
                ),
            ));
        };
        if w.used_pct >= ceiling {
            return Some(LeverEvaluation {
                lever: LeverId::EndOfWindowBurn,
                enabled: true,
                status: LeverStatus::Hold,
                reason: Some("blocked_by_weekly_reserve".to_owned()),
                guidance: format!(
                    "Suppress 5h end-of-window burn for {provider}: weekly usage is already {:.1}% (at/above {:.1}% reserve).",
                    w.used_pct, ceiling
                ),
                action: LeverAction::HoldBurnCompanionReserve {
                    blocked_by: BurnWindowKind::Weekly,
                    companion_used_pct: w.used_pct,
                },
            });
        }
    }
    if weekly_triggered {
        match five_hour {
            FiveHourParsed::Unknown => {
                return Some(unknown_eval(
                    LeverId::EndOfWindowBurn,
                    "five_hour_telemetry_unknown",
                    format!(
                        "End-of-window 7d burn for {provider} is unknown because 5h usage reading is missing or stale."
                    ),
                ));
            }
            FiveHourParsed::Active(w) if w.used_pct >= ceiling => {
                return Some(LeverEvaluation {
                    lever: LeverId::EndOfWindowBurn,
                    enabled: true,
                    status: LeverStatus::Hold,
                    reason: Some("blocked_by_five_hour_reserve".to_owned()),
                    guidance: format!(
                        "Wait to burn 7d surplus for {provider}: current 5h window is already {:.1}% (resets in {}).",
                        w.used_pct,
                        format_duration_short(w.remaining_s)
                    ),
                    action: LeverAction::HoldBurnCompanionReserve {
                        blocked_by: BurnWindowKind::FiveHour,
                        companion_used_pct: w.used_pct,
                    },
                });
            }
            FiveHourParsed::Active(_) | FiveHourParsed::Idle => {}
        }
    }
    None
}

/// Queued low-risk tasks that fit, in queue order, inside `headroom_pct`.
fn suggest_burn_tasks(
    queued_tasks: &[QueuedTask],
    max_tasks: usize,
    headroom_pct: f64,
) -> Vec<BurnTaskSuggestion> {
    let mut remaining_headroom_pct = headroom_pct;
    let mut suggested_tasks: Vec<BurnTaskSuggestion> = Vec::new();
    for task in queued_tasks {
        if suggested_tasks.len() >= max_tasks {
            break;
        }
        if task.risk != TaskRisk::Low
            || !task.category.is_low_risk_burn_eligible()
            || task.id.trim().is_empty()
            || task.title.trim().is_empty()
        {
            continue;
        }
        let Some(cost) = task.estimated_cost_pct else {
            continue;
        };
        if !cost.is_finite() || cost < 0.0 || cost > remaining_headroom_pct {
            continue;
        }
        remaining_headroom_pct = (remaining_headroom_pct - cost).max(0.0);
        suggested_tasks.push(BurnTaskSuggestion {
            id: task.id.trim().to_owned(),
            title: task.title.trim().to_owned(),
            category: task.category,
            repo: non_empty_trimmed(task.repo.as_deref()),
            estimated_cost_pct: task.estimated_cost_pct.map(round_1),
        });
    }
    suggested_tasks
}
