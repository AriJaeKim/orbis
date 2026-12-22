//! Pure lifecycle evaluation. Only a successful caller may commit next_armed.
use super::*;
use crate::threads::profile::ThreadRuntime;
use fw_contract::thread_lifecycle::{
    ThreadLifecycleCacheImpact, ThreadLifecycleCosts, ThreadLifecycleDecision::*,
    ThreadLifecycleEvaluation, ThreadLifecycleObservation as Observation,
};

const MIN_WINDOW: u64 = 64_000;
const HIGH_BLOAT: f64 = 0.60;

struct Model {
    provider: &'static str,
    reserve_tokens: u64,
    read_rate: f64,
    price_break_tokens: u64,
}

fn model(id: &str) -> Option<Model> {
    let (provider, reserve_tokens, read_rate, price_break_tokens) = match id {
        "claude-opus-5-6" => ("claude", 16000, 0.05, MAX_THRESHOLD_TOKENS),
        "claude-opus-5-5" => ("claude", 16000, 0.05, MAX_THRESHOLD_TOKENS),
        "claude-sonnet-5-5" => ("claude", 16000, 0.05, MAX_THRESHOLD_TOKENS),
        "claude-fable-5-2" => ("claude", 16000, 0.025, MAX_THRESHOLD_TOKENS),
        "claude-haiku-5-5" => ("claude", 12000, 0.10, 100000),
        "gpt-6.3-astra" => ("codex", 32000, 0.05, 272000),
        "gpt-6.2-astra" => ("codex", 32000, 0.05, 272000),
        "gpt-6.2-sol" => ("codex", 32000, 0.05, 272000),
        "gpt-6-luna" => ("codex", 32000, 0.05, 272000),
        "gpt-6.1-terra" => ("codex", 32000, 0.05, 272000),
        "gemini-4-neon" => ("gemini", 24000, 0.05, MAX_THRESHOLD_TOKENS),
        "gemini-4-carbon" => ("gemini", 24000, 0.05, MAX_THRESHOLD_TOKENS),
        "gemini-4-hydrogen" => ("gemini", 24000, 0.05, MAX_THRESHOLD_TOKENS),
        _ => return None,
    };
    Some(Model {
        provider,
        reserve_tokens,
        read_rate,
        price_break_tokens,
    })
}

pub(crate) fn supported(x: &Observation, window: u64) -> bool {
    validate(x).is_ok() && (MIN_WINDOW..=MAX_THRESHOLD_TOKENS).contains(&window)
}

fn validate(x: &Observation) -> Result<Model, &'static str> {
    let m = model(&x.model).ok_or("invalid_model_provider")?;
    let provider = match x.provider.as_str() {
        "claudeAgent" | "anthropic" => "claude",
        "openai" => "codex",
        "antigravity" | "agy" => "gemini",
        name => name,
    };
    if m.provider != provider {
        return Err("invalid_model_provider");
    }
    if !(MIN_WINDOW..=MAX_THRESHOLD_TOKENS).contains(&x.context_window)
        || x.current_tokens > MAX_THRESHOLD_TOKENS
        || x.avg_turn_growth_tokens > MAX_THRESHOLD_TOKENS
        || x.prefix_tokens > MAX_THRESHOLD_TOKENS
        || !(1..=MAX_THRESHOLD_TOKENS).contains(&x.bookmark_tokens)
        || !(256..=8192).contains(&x.summary_tokens)
        || !(1..=100).contains(&x.horizon_turns)
        || !(1..=100).contains(&x.max_compactions_before_clear)
        || !(0.0..=1.0).contains(&x.tool_output_bloat_ratio)
        || !(0.0..=1.0).contains(&x.stale_turn_ratio)
    {
        return Err("invalid_observation");
    }
    if !matches!(
        (provider, x.cache_ttl_seconds),
        (_, None) | ("claude", Some(300 | 3600)) | ("codex", Some(1800 | 43200))
    ) {
        return Err("invalid_cache_ttl");
    }
    Ok(m)
}

fn retained(x: &Observation) -> u64 {
    x.summary_tokens + x.current_tokens.saturating_sub(x.prefix_tokens) / 10
}

fn costs(x: &Observation, m: &Model, prior: u32) -> ThreadLifecycleCosts {
    let (n, c, p, s, b) = (
        f64::from(x.horizon_turns),
        x.current_tokens as f64,
        x.prefix_tokens as f64,
        x.summary_tokens as f64,
        x.bookmark_tokens as f64,
    );
    let (read, write) = if x.cache_state == "warm" {
        (
            m.read_rate,
            match x.cache_ttl_seconds {
                Some(3600) => 2.,
                Some(300) => 1.25,
                Some(43200) => 2.5,
                Some(1800) => 1.25,
                // Observed Claude cache TTL defaults to 1h (3600s) -> 2x write.
                None if m.provider == "claude" => 2.,
                _ if m.provider == "gemini" => 1.,
                _ => 1.25,
            },
        )
    } else {
        (1., 1.)
    };
    let first = write + (n - 1.) * read;
    let bust = if x.compact_mutates_prefix {
        p * (write - read)
    } else {
        0.
    };
    let drift =
        (0.25 * f64::from(prior) + 0.35 * x.tool_output_bloat_ratio + 0.15 * x.stale_turn_ratio)
            .min(1.);
    let recovery = if x.task_handoff_complete { 0.01 } else { 0.40 }
        + (0.50 * f64::from(x.active_uncommitted_edit)
            + 0.35 * f64::from(x.active_multi_file_diff)
            + 0.40 * f64::from(x.live_subagent_wait)
            + 0.50 * f64::from(x.mid_tool_chain));
    let (input, output) = match x.current_tokens > m.price_break_tokens {
        true if x.model == "claude-haiku-5-5" => (5., 25.),
        true if m.provider == "codex" => (2., 7.5),
        _ => (1., 5.),
    };
    let compact = (c * read * input
        + s * output
        + p * n * read
        + bust
        + retained(x) as f64 * first
        + drift * c)
        .round_ties_even() as u64;
    let clear = (5. * b + (p + b) * first + recovery * c).round_ties_even() as u64;
    let gap = compact.abs_diff(clear);
    let savings = 100. * gap as f64 / compact.max(clear) as f64;
    ThreadLifecycleCosts {
        compact_effective_tokens: compact,
        clear_restore_effective_tokens: clear,
        estimated_savings_tokens: gap,
        estimated_savings_pct: format!("{savings:.2}").parse().expect("finite percentage"),
        cache_impact: ThreadLifecycleCacheImpact {
            read_multiplier: read,
            write_multiplier: write,
            prefix_bust_tokens: bust.round_ties_even() as u64,
            cold_rebuild_tokens: (p * write).round_ties_even() as u64,
        },
        drift_score: format!("{drift:.6}").parse().expect("finite drift"),
    }
}

pub(crate) fn evaluate(
    x: &Observation,
    policy: &ContextPolicy,
    runtime: &ThreadRuntime,
) -> Result<ThreadLifecycleEvaluation, &'static str> {
    evaluate_at_idle(x, policy, runtime, None)
}

pub(crate) fn evaluate_at_idle(
    x: &Observation,
    policy: &ContextPolicy,
    runtime: &ThreadRuntime,
    idle_minutes: Option<u32>,
) -> Result<ThreadLifecycleEvaluation, &'static str> {
    let m = validate(x)?;
    policy.validate_persisted()?;
    let task = match x.task_profile.as_str() {
        "quick" => ContextTaskKind::Quick,
        "standard" => ContextTaskKind::Standard,
        "deep_research" => ContextTaskKind::DeepResearch,
        "long_session" => ContextTaskKind::LongSession,
        _ => return Err("invalid_task_profile"),
    };
    if !matches!(x.cache_state.as_str(), "cold" | "unknown" | "warm") {
        return Err("invalid_cache_state");
    }
    let effort = x
        .effort
        .as_deref()
        .map(|s| serde_json::from_value(serde_json::json!(s)))
        .transpose()
        .map_err(|_| "invalid_effort")?;
    let saved_compact_enabled = policy.auto_compact_enabled;
    let policy = policy.effective_for_context(Some(&x.model), Some(task), effort, x.context_window);
    let w = policy
        .effective_window_tokens(x.context_window)
        .ok_or("invalid_window")?;
    let growth = x.avg_turn_growth_tokens;
    let hard_ceiling = w.saturating_sub(m.reserve_tokens).max(8000);
    let ceiling = (95 * w / 100)
        .min(w.saturating_sub(m.reserve_tokens + growth))
        .max(8000);
    let max_below_window = w.saturating_sub(1).max(MIN_THRESHOLD_TOKENS);
    // Saved policies (including migrated or cross-model globals) are capped to the real model
    // window at evaluation time so prompts never fail with HTTP 400 due to saved thresholds.
    let compact_backstop = if let Some(explicit_compact) = policy.auto_compact_threshold_tokens {
        if explicit_compact >= w {
            ceiling.min(max_below_window).max(MIN_THRESHOLD_TOKENS)
        } else {
            explicit_compact.min(hard_ceiling).max(MIN_THRESHOLD_TOKENS)
        }
    } else {
        (w * u64::from(policy.auto_compact_threshold_pct))
            .div_ceil(100)
            .min(ceiling)
            .min(max_below_window)
            .max(MIN_THRESHOLD_TOKENS)
    };
    let clear_disabled = !policy.auto_clear_enabled
        || !policy.auto_bookmark_enabled
        || !policy.auto_restore_enabled
        || matches!(policy.auto_clear_trigger, AutoClearTrigger::ManualOnly);
    // A small selected window turns compaction off in favor of clearing. When this thread
    // cannot clear, compaction is its only backstop, so honor the saved switch.
    let compact_allowed =
        policy.auto_compact_enabled || (clear_disabled && saved_compact_enabled);
    let check_headroom = compact_allowed && !clear_disabled;
    let raw_clear = if let Some(explicit_clear) = policy.auto_clear_threshold_tokens {
        explicit_clear.min(max_below_window).max(MIN_THRESHOLD_TOKENS)
    } else if let Some(explicit_clear_pct) = policy.auto_clear_threshold_pct {
        (w * u64::from(explicit_clear_pct) / 100)
            .min(max_below_window)
            .max(MIN_THRESHOLD_TOKENS)
    } else {
        (w * u64::from(DEFAULT_AUTO_CLEAR_THRESHOLD_PCT) / 100)
            .min(max_below_window)
            .max(MIN_THRESHOLD_TOKENS)
    };
    let clear_limit = if check_headroom
        && raw_clear.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) > compact_backstop
    {
        if compact_backstop >= MIN_THRESHOLD_TOKENS + MIN_CLEAR_COMPACT_HEADROOM_TOKENS {
            compact_backstop - MIN_CLEAR_COMPACT_HEADROOM_TOKENS
        } else {
            // No room for headroom. Clearing still runs first, and a blocked clear keeps
            // compaction as its backstop.
            raw_clear.min(compact_backstop)
        }
    } else {
        raw_clear
    };
    let rearm = policy
        .compact_rearm_pct
        .map_or(compact_backstop * 80 / 100, |pct| {
            let base = if policy.auto_compact_threshold_tokens.is_some() {
                compact_backstop
            } else {
                w
            };
            (base * u64::from(pct) / 100).min(compact_backstop.saturating_sub(1))
        });
    let cost = costs(x, &m, runtime.prior_compactions);
    let c = x.current_tokens;
    let armed = runtime.hysteresis_armed || c <= rearm;
    let clear_hit = c >= clear_limit;
    let backstop_hit = c >= compact_backstop;
    let at_hard_ceiling = c >= hard_ceiling || c > x.context_window;
    let hit = clear_hit || backstop_hit;
    let mut action = Defer;
    let mut require_bookmark_verified = false;
    let mut reasons = Vec::new();
    let idle_due = matches!(policy.auto_clear_trigger, AutoClearTrigger::AfterIdleMinutes(minutes)
        if idle_minutes.is_some_and(|idle| idle >= minutes));
    let after_handoff = matches!(
        policy.auto_clear_trigger,
        AutoClearTrigger::AfterTaskHandoff
    );
    let handoff_due = after_handoff && x.task_handoff_complete;
    if !hit && !idle_due && !handoff_due {
        reasons.push("below_trigger");
        if armed && !runtime.hysteresis_armed {
            reasons.push("rearmed")
        }
    } else {
        if handoff_due {
            reasons.push("task_handoff")
        }
        if c > x.context_window {
            reasons.push("over_window")
        } else if backstop_hit {
            reasons.push("compact_backstop")
        }
        if clear_hit {
            reasons.push("clear_limit")
        }
        if runtime.prior_compactions >= x.max_compactions_before_clear {
            reasons.push("compaction_limit")
        }
        if x.task_handoff_complete && x.tool_output_bloat_ratio >= HIGH_BLOAT {
            reasons.push("bloated_handoff")
        }
        if idle_due {
            reasons.push("idle_timeout")
        }
        let blockers = [
            (x.mid_tool_chain, "mid_tool_chain"),
            (x.live_subagent_wait, "live_subagent_wait"),
            (x.active_uncommitted_edit, "active_uncommitted_edit"),
            (x.bookmark_unavailable, "bookmark_unavailable"),
            (
                x.prefix_tokens + x.bookmark_tokens >= clear_limit,
                "restore_too_large",
            ),
            (clear_disabled, "clear_disabled"),
        ];
        let blocked = blockers.iter().any(|b| b.0);
        reasons.extend(
            blockers
                .into_iter()
                .filter_map(|(flag, name)| flag.then_some(name)),
        );
        // Below the reviewed window size the prompt path lets a live delegate block the clear
        // but not the compaction backstop.
        if x.mid_tool_chain || (x.live_subagent_wait && w >= MIN_WINDOW) {
            reasons.push("wait_for_idle");
            if at_hard_ceiling && !clear_disabled {
                reasons.push("blocked_at_ceiling");
            }
        } else if !blocked {
            // At the clear limit (or handoff/idle): require snapshot + SHA verification, then clear.
            action = ClearBookmarkRestore;
            require_bookmark_verified = true;
        } else if !backstop_hit {
            // Never fall back to Compact when clear is blocked below the compact backstop.
            reasons.push(if !hit {
                "idle_clear_blocked"
            } else {
                "clear_blocked_defer"
            });
        } else if !compact_allowed {
            reasons.push("compact_disabled");
            if at_hard_ceiling && !clear_disabled {
                reasons.push("blocked_at_ceiling");
            }
        } else if !armed {
            reasons.push("hysteresis_hold");
            if at_hard_ceiling && !clear_disabled {
                reasons.push("blocked_at_ceiling");
            }
        } else if x.prefix_tokens + retained(x) >= w {
            reasons.push("compact_too_large");
            if at_hard_ceiling && !clear_disabled {
                reasons.push("blocked_at_ceiling");
            }
        } else {
            // Compact only at the compact backstop. Prefer a verified snapshot; if snapshot
            // fails/unavailable at the backstop, compact anyway and raise an alert.
            action = Compact;
            if !policy.auto_bookmark_enabled {
                // Bookmarks are switched off: compact without saving or demanding one.
                reasons.push("backstop_fallback");
            } else if x.bookmark_unavailable {
                require_bookmark_verified = false;
                reasons.push("snapshot_failed_backstop_alert");
            } else {
                require_bookmark_verified = true;
                reasons.push("backstop_fallback");
            }
        }
    }
    Ok(ThreadLifecycleEvaluation {
        trigger_hit: hit,
        ideal_trigger_tokens: compact_backstop,
        hard_clear_tokens: clear_limit,
        rearm_tokens: rearm,
        decision: action,
        reason_codes: reasons.into_iter().map(String::from).collect(),
        require_bookmark_verified,
        next_armed: if action == Defer {
            armed
        } else {
            action != Compact
        },
        cost_comparison: cost,
    })
}

#[cfg(test)]
mod tests;
