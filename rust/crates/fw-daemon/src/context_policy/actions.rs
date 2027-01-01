use super::*;

const QUICK_TASK_WINDOW_BASE_PCT: i32 = 25;
const STANDARD_TASK_WINDOW_BASE_PCT: i32 = 50;
const DEEP_RESEARCH_TASK_WINDOW_BASE_PCT: i32 = 75;
const LONG_SESSION_TASK_WINDOW_BASE_PCT: i32 = 100;
const LOW_EFFORT_WINDOW_DELTA_PCT: i32 = -10;
const MEDIUM_EFFORT_WINDOW_DELTA_PCT: i32 = 0;
const HIGH_EFFORT_WINDOW_DELTA_PCT: i32 = 15;
const MAX_EFFORT_WINDOW_DELTA_PCT: i32 = 25;
const MIN_RECOMMENDED_WINDOW_PCT: i32 = 15;
const MAX_RECOMMENDED_WINDOW_PCT: i32 = 100;
const RECOMMENDED_WINDOW_PCT_DENOMINATOR: u64 = 100;

/// Per-thread hysteresis latch for dual-watermark compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionHysteresis {
    armed: bool,
}

impl Default for CompactionHysteresis {
    fn default() -> Self {
        Self { armed: true }
    }
}

impl CompactionHysteresis {
    pub(crate) fn from_runtime(armed: bool) -> Self {
        Self { armed }
    }

    /// Returns a freshly armed hysteresis latch.
    pub const fn armed() -> Self {
        Self { armed: true }
    }

    /// Returns whether compaction is currently armed to fire at the upper threshold.
    pub const fn is_armed(self) -> bool {
        self.armed
    }

    /// Explicitly rearms the latch (e.g. after a manual clear).
    pub fn rearm(&mut self) {
        self.armed = true;
    }
}

/// Clamp a requested `max_tokens` output budget to the remaining context window headroom.
///
/// Computes `effective_window = policy.effective_window_tokens(model_max_tokens)`:
/// - Returns `None` if `requested_max_tokens == 0` or the remaining headroom after subtracting
///   `estimated_input_tokens` and `safety_margin_tokens` is `0` (window exhausted).
/// - Returns `Some(requested_max_tokens)` unchanged when `effective_window` is unknown (`None`).
/// - Otherwise returns `Some(min(requested_max_tokens, remaining))` in `1..=requested_max_tokens`.
pub fn clamp_max_output_tokens(
    policy: &ContextPolicy,
    requested_max_tokens: u32,
    estimated_input_tokens: u64,
    model_max_tokens: u64,
    safety_margin_tokens: u64,
) -> Option<u32> {
    if requested_max_tokens == 0 {
        return None;
    }
    let Some(window) = policy.effective_window_tokens(model_max_tokens) else {
        return Some(requested_max_tokens);
    };
    let remaining = window
        .saturating_sub(estimated_input_tokens)
        .saturating_sub(safety_margin_tokens);
    if remaining == 0 {
        return None;
    }
    Some(remaining.min(u64::from(requested_max_tokens)) as u32)
}

/// Clear takes priority over compact. Callers must supply a handoff before
/// executing a clear, even for capacity and idle triggers.
pub fn evaluate_context_action(
    policy: &ContextPolicy,
    usage_pct: Option<u8>,
    idle_minutes: u32,
    task_handoff_complete: bool,
) -> ContextAction {
    let mut always_armed = CompactionHysteresis::armed();
    evaluate_context_action_with_hysteresis(
        policy,
        usage_pct,
        idle_minutes,
        task_handoff_complete,
        &mut always_armed,
    )
}

/// Dual-watermark hysteresis evaluation.
///
/// When `policy.compact_rearm_pct` is set, firing `ContextAction::Compact` disarms `hysteresis`
/// until `usage_pct` drops to or below `compact_rearm_pct` (or a clear fires), preventing repeated
/// compactions from thrashing KV prefix caches while usage hovers near the upper threshold.
pub fn evaluate_context_action_with_hysteresis(
    policy: &ContextPolicy,
    usage_pct: Option<u8>,
    idle_minutes: u32,
    task_handoff_complete: bool,
    hysteresis: &mut CompactionHysteresis,
) -> ContextAction {
    if policy.validate_persisted().is_err() {
        return ContextAction::None;
    }
    let Some(usage_pct) = usage_pct else {
        return ContextAction::None;
    };
    if let Some(rearm_pct) = policy.compact_rearm_pct
        && usage_pct <= rearm_pct
    {
        hysteresis.armed = true;
    }
    if policy.auto_clear_enabled
        && (policy
            .auto_clear_threshold_pct
            .is_some_and(|pct| usage_pct >= pct)
            || match policy.auto_clear_trigger {
                AutoClearTrigger::AfterTaskHandoff => task_handoff_complete,
                AutoClearTrigger::At95PctFull => usage_pct >= AUTO_CLEAR_AT_95_THRESHOLD_PCT,
                AutoClearTrigger::AfterIdleMinutes(minutes) => idle_minutes >= minutes,
                AutoClearTrigger::ManualOnly => false,
            })
    {
        hysteresis.armed = true;
        return ContextAction::ClearWithHandoff;
    }
    if policy.auto_compact_enabled && usage_pct >= policy.auto_compact_threshold_pct {
        if policy.compact_rearm_pct.is_some() {
            if hysteresis.armed {
                hysteresis.armed = false;
                return ContextAction::Compact;
            }
            return ContextAction::None;
        }
        return ContextAction::Compact;
    }
    ContextAction::None
}

/// Token-aware context action evaluation in which clearing always runs before compaction.
///
/// Evaluates configurable token thresholds (`auto_clear_threshold_tokens`,
/// `auto_compact_threshold_tokens`) alongside percentage thresholds (`auto_clear_threshold_pct`,
/// `auto_compact_threshold_pct`) and trigger conditions. Explicit token thresholds still work when
/// `model_max_tokens` is unknown (`0`), while percentage thresholds safely skip when unknown.
/// In a known window, the clear limit is first bounded below the compaction backstop, whether
/// each side was saved as tokens or as a percentage.
pub fn evaluate_context_action_for_tokens(
    policy: &ContextPolicy,
    used_tokens: u64,
    model_max_tokens: u64,
    idle_minutes: u32,
    task_handoff_complete: bool,
    hysteresis: &mut CompactionHysteresis,
) -> ContextAction {
    if policy.validate_persisted().is_err() {
        return ContextAction::None;
    }
    let usage_pct = policy.usage_pct(used_tokens, model_max_tokens);
    let limits = policy.token_thresholds_within(model_max_tokens);
    if let Some(rearm_pct) = policy.compact_rearm_pct {
        let should_rearm = if let Some(limit) = limits.auto_compact_threshold_tokens {
            // Never rearm while still at/above the token compact threshold; rearm once
            // usage drops to or below `rearm_pct`% of the compact token threshold.
            used_tokens < limit
                && u128::from(used_tokens) * PERCENT_SCALE
                    <= u128::from(limit) * u128::from(rearm_pct)
        } else {
            policy
                .effective_window_tokens(model_max_tokens)
                .is_some_and(|window| {
                    u128::from(used_tokens) * PERCENT_SCALE
                        <= u128::from(window) * u128::from(rearm_pct)
                })
        };
        if should_rearm {
            hysteresis.armed = true;
        }
    }
    if policy.auto_clear_enabled {
        let threshold_clear = if let Some(limit) = limits.auto_clear_threshold_tokens {
            used_tokens >= limit
        } else {
            policy
                .auto_clear_threshold_pct
                .is_some_and(|limit| usage_pct.is_some_and(|u| u >= limit))
        };
        let trigger_clear = match policy.auto_clear_trigger {
            AutoClearTrigger::AfterTaskHandoff => task_handoff_complete,
            AutoClearTrigger::At95PctFull => {
                usage_pct.is_some_and(|u| u >= AUTO_CLEAR_AT_95_THRESHOLD_PCT)
            }
            AutoClearTrigger::AfterIdleMinutes(minutes) => idle_minutes >= minutes,
            AutoClearTrigger::ManualOnly => false,
        };
        if threshold_clear || trigger_clear {
            hysteresis.armed = true;
            return ContextAction::ClearWithHandoff;
        }
    }
    if policy.auto_compact_enabled {
        let compact_hit = if let Some(limit) = limits.auto_compact_threshold_tokens {
            used_tokens >= limit
        } else {
            usage_pct.is_some_and(|u| u >= policy.auto_compact_threshold_pct)
        };
        if compact_hit {
            if policy.compact_rearm_pct.is_some() {
                if hysteresis.armed {
                    hysteresis.armed = false;
                    return ContextAction::Compact;
                }
                return ContextAction::None;
            }
            return ContextAction::Compact;
        }
    }
    ContextAction::None
}

/// Context-aware evaluation that resolves per-model/per-task/per-effort token threshold overrides
/// and optional auto-selected context windows before evaluating. Clearing runs before compaction.
#[allow(
    clippy::too_many_arguments,
    reason = "each argument is an independent observation the policy weighs"
)]
pub fn evaluate_context_action_for_context(
    policy: &ContextPolicy,
    model: Option<&str>,
    task: Option<ContextTaskKind>,
    effort: Option<ContextEffort>,
    used_tokens: u64,
    model_max_tokens: u64,
    idle_minutes: u32,
    task_handoff_complete: bool,
    hysteresis: &mut CompactionHysteresis,
) -> ContextAction {
    if policy.validate_persisted().is_err() {
        return ContextAction::None;
    }
    let effective = policy.effective_for_context(model, task, effort, model_max_tokens);
    evaluate_context_action_for_tokens(
        &effective,
        used_tokens,
        model_max_tokens,
        idle_minutes,
        task_handoff_complete,
        hysteresis,
    )
}

/// Editable starting points, derived from the same sizing rules as automatic selection.
/// Every preset satisfies `clear + MIN_CLEAR_COMPACT_HEADROOM_TOKENS <= compact` (disabling
/// explicit token compact when the task window is too small for 40K headroom).
pub(crate) fn window_presets() -> Vec<ContextThresholdOverride> {
    use ContextTaskKind::*;
    [Quick, Standard, DeepResearch, LongSession]
        .into_iter()
        .map(|task| {
            let window = u64::from(
                recommended_context_window_k_tokens(
                    task,
                    crate::handoff_budget::DEFAULT_CONTEXT_WINDOW,
                    ContextEffort::Medium,
                )
                .expect("default capacity supports all task presets"),
            ) * TOKENS_PER_K;
            let compact_target = window * u64::from(DEFAULT_AUTO_COMPACT_THRESHOLD_PCT)
                / RECOMMENDED_WINDOW_PCT_DENOMINATOR;
            let clear_target = (window * u64::from(DEFAULT_AUTO_CLEAR_THRESHOLD_PCT)
                / RECOMMENDED_WINDOW_PCT_DENOMINATOR)
                .max(MIN_THRESHOLD_TOKENS);
            let (auto_clear, auto_compact) =
                if compact_target >= MIN_THRESHOLD_TOKENS + MIN_CLEAR_COMPACT_HEADROOM_TOKENS
                    && compact_target < window
                {
                    let clear = clear_target
                        .min(compact_target - MIN_CLEAR_COMPACT_HEADROOM_TOKENS)
                        .max(MIN_THRESHOLD_TOKENS);
                    (clear, Some(compact_target))
                } else {
                    (clear_target, None)
                };
            ContextThresholdOverride {
                task: Some(task),
                model: None,
                effort: None,
                auto_compact_threshold_tokens: auto_compact,
                auto_clear_threshold_tokens: Some(auto_clear),
            }
        })
        .collect()
}

/// Auto-select an optimal context window (in K tokens, `8..=2000`) for a given task profile,
/// model capacity, and effort tier.
///
/// Returns `None` when `model_max_tokens` is unknown (`0`) or below the `8_000`-token minimum.
/// Never exceeds `model_max_tokens / 1000` or the `2000` K policy ceiling.
pub fn recommended_context_window_k_tokens(
    task: ContextTaskKind,
    model_max_tokens: u64,
    effort: ContextEffort,
) -> Option<u32> {
    let max_k = u64::from(MAX_CONTEXT_WINDOW_K_TOKENS);
    let min_k = u64::from(MIN_CONTEXT_WINDOW_K_TOKENS);
    let model_k = (model_max_tokens / TOKENS_PER_K).min(max_k);
    if model_k < min_k {
        return None;
    }
    let base_pct: i32 = match task {
        ContextTaskKind::Quick => QUICK_TASK_WINDOW_BASE_PCT,
        ContextTaskKind::Standard => STANDARD_TASK_WINDOW_BASE_PCT,
        ContextTaskKind::DeepResearch => DEEP_RESEARCH_TASK_WINDOW_BASE_PCT,
        ContextTaskKind::LongSession => LONG_SESSION_TASK_WINDOW_BASE_PCT,
    };
    let effort_delta: i32 = match effort {
        ContextEffort::Low => LOW_EFFORT_WINDOW_DELTA_PCT,
        ContextEffort::Medium => MEDIUM_EFFORT_WINDOW_DELTA_PCT,
        ContextEffort::High => HIGH_EFFORT_WINDOW_DELTA_PCT,
        ContextEffort::Max => MAX_EFFORT_WINDOW_DELTA_PCT,
    };
    let effective_pct = (base_pct + effort_delta)
        .clamp(MIN_RECOMMENDED_WINDOW_PCT, MAX_RECOMMENDED_WINDOW_PCT)
        as u64;
    let target_k = (model_k * effective_pct) / RECOMMENDED_WINDOW_PCT_DENOMINATOR;
    Some(target_k.clamp(min_k, model_k) as u32)
}

/// Decide whether a recurring `continue`-mode schedule should proactively run a quiet
/// `/compact` immediately after its turn completes while the provider's KV prompt cache
/// is still warm (`#51064`).
///
/// Returns `true` only when `policy` is valid, `is_continue_mode` is `true`,
/// `next_run_gap_secs > ttl`, and `current_tokens >= min_tokens`.
pub fn should_warm_cache_compact(
    is_continue_mode: bool,
    next_run_gap_secs: u64,
    current_tokens: u64,
    policy: &ContextPolicy,
) -> bool {
    if !is_continue_mode
        || policy.validate_persisted().is_err()
        || evaluate_context_action_for_tokens(
            policy,
            current_tokens,
            0,
            0,
            false,
            &mut CompactionHysteresis::armed(),
        ) == ContextAction::ClearWithHandoff
    {
        return false;
    }
    let ttl = policy.effective_warm_cache_compact_ttl_secs();
    let min_tokens = policy.effective_warm_cache_min_tokens();
    next_run_gap_secs > ttl && current_tokens >= min_tokens
}
