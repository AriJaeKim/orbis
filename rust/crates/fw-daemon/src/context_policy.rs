#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// Default `auto_compact_threshold_pct` percentage.
pub const DEFAULT_AUTO_COMPACT_THRESHOLD_PCT: u8 = 85;
/// Minimum allowed `auto_compact_threshold_pct` percentage.
pub const MIN_AUTO_COMPACT_THRESHOLD_PCT: u8 = 50;
/// Maximum allowed `auto_compact_threshold_pct` percentage.
pub const MAX_AUTO_COMPACT_THRESHOLD_PCT: u8 = 95;
/// Minimum allowed `context_window_k_tokens` (in thousands of tokens).
pub const MIN_CONTEXT_WINDOW_K_TOKENS: u32 = 8;
/// Maximum allowed `context_window_k_tokens` (in thousands of tokens).
pub const MAX_CONTEXT_WINDOW_K_TOKENS: u32 = 2_000;
/// Conversion factor from K-tokens to raw tokens.
pub const TOKENS_PER_K: u64 = 1_000;
/// Built-in percentage threshold for [`AutoClearTrigger::At95PctFull`].
pub const AUTO_CLEAR_AT_95_THRESHOLD_PCT: u8 = 95;
/// Minimum allowed `compact_rearm_pct` lower watermark.
pub const MIN_COMPACT_REARM_PCT: u8 = 30;
/// Minimum allowed `compaction_max_output_tokens`.
pub const MIN_COMPACTION_MAX_OUTPUT_TOKENS: u32 = 256;
/// Maximum allowed `compaction_max_output_tokens`.
pub const MAX_COMPACTION_MAX_OUTPUT_TOKENS: u32 = 8192;
/// Maximum byte length for `compaction_model` or override `model` identifiers.
pub const MAX_COMPACTION_MODEL_LEN: usize = 128;
/// Minimum allowed token-based threshold (`auto_compact_threshold_tokens` / `auto_clear_threshold_tokens`).
pub const MIN_THRESHOLD_TOKENS: u64 = 4_000;
/// Maximum allowed token-based threshold (`auto_compact_threshold_tokens` / `auto_clear_threshold_tokens`).
pub const MAX_THRESHOLD_TOKENS: u64 = 2_000_000;
/// Maximum number of per-model/per-task/per-effort token threshold override rules.
pub const MAX_THRESHOLD_OVERRIDES: usize = 32;
/// Minimum allowed configurable `auto_clear_threshold_pct`.
pub const MIN_AUTO_CLEAR_THRESHOLD_PCT: u8 = 55;
/// Maximum allowed configurable `auto_clear_threshold_pct`.
pub const MAX_AUTO_CLEAR_THRESHOLD_PCT: u8 = 99;
/// Default warm-cache TTL in seconds (5-minute KV prompt cache window) for recurring
/// `continue` schedules (`#51064`).
pub const DEFAULT_WARM_CACHE_TTL_SECS: u64 = 300;
/// Minimum allowed `warm_cache_compact_ttl_secs` (1 minute).
pub const MIN_WARM_CACHE_TTL_SECS: u64 = 60;
/// Maximum allowed `warm_cache_compact_ttl_secs` (1 hour).
pub const MAX_WARM_CACHE_TTL_SECS: u64 = 3600;
/// Default minimum thread token count before proactive warm-cache `/compact` triggers.
pub const DEFAULT_WARM_CACHE_MIN_TOKENS: u64 = 20_000;
/// Minimum allowed configurable `warm_cache_min_tokens`.
pub const MIN_WARM_CACHE_MIN_TOKENS: u64 = 1;

const PERCENT_SCALE: u128 = 100;
const MAX_USAGE_PCT: u128 = 100;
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

/// Settings shared by the daemon and its context controls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextPolicy {
    pub auto_compact_enabled: bool,
    pub auto_compact_threshold_pct: u8,
    pub auto_clear_enabled: bool,
    pub auto_clear_trigger: AutoClearTrigger,
    /// None selects the model's maximum.
    pub context_window_k_tokens: Option<u32>,
    /// Optional lower hysteresis watermark (`30..auto_compact_threshold_pct`).
    /// When set, compaction disarms after firing and only rearms once usage drops to or below
    /// this percentage, keeping threads append-only inside the deadband to preserve KV prefix caches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_rearm_pct: Option<u8>,
    /// Optional dedicated cheap/local model ID used for housekeeping compaction summaries.
    /// Rejects forbidden models (e.g. `gemini-4-carbon`) fail-closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_model: Option<String>,
    /// Optional output token cap (`256..=8192`) for compaction summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_max_output_tokens: Option<u32>,
    /// Optional token-based auto-compact threshold (`4_000..=2_000_000`).
    /// When set, `evaluate_context_action_for_tokens` uses this token ceiling instead of `auto_compact_threshold_pct`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_threshold_tokens: Option<u64>,
    /// Optional higher token threshold (`4_000..=2_000_000`) for automatic context clearing.
    /// Must be strictly greater than `auto_compact_threshold_tokens` when both are set (`Auto-Clear > Auto-Compact`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_clear_threshold_tokens: Option<u64>,
    /// Optional configurable percentage threshold (`55..=99`) for automatic context clearing.
    /// Must be strictly greater than `auto_compact_threshold_pct` (`Auto-Clear > Auto-Compact`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_clear_threshold_pct: Option<u8>,
    /// Optional opt-in flag to auto-select the optimal context window per task, model, and effort
    /// via `recommended_context_window_k_tokens` when `context_window_k_tokens` is `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_select_window: Option<bool>,
    /// Optional warm-cache TTL in seconds (`60..=3600`, defaults to `DEFAULT_WARM_CACHE_TTL_SECS`)
    /// used by `should_warm_cache_compact` for recurring `continue`-mode schedules (`#51064`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_cache_compact_ttl_secs: Option<u64>,
    /// Optional minimum thread token count (`1..=2_000_000`, defaults to
    /// `DEFAULT_WARM_CACHE_MIN_TOKENS`) required before warm-cache `/compact` fires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_cache_min_tokens: Option<u64>,
    /// Optional per-model, per-task, and/or per-effort token threshold overrides.
    /// The most specific matching rule overrides the global token thresholds while enforcing
    /// `auto_clear_threshold_tokens > auto_compact_threshold_tokens`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threshold_overrides: Vec<ContextThresholdOverride>,
}

/// Per-model, per-task, and/or per-effort override for Auto-Compact and Auto-Clear token thresholds.
///
/// Any omitted selector (`model`, `task`, `effort`) acts as a wildcard. At least one selector
/// and at least one token threshold must be configured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextThresholdOverride {
    /// Optional model identifier this override applies to (exact trimmed ASCII match).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional task profile this override applies to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<ContextTaskKind>,
    /// Optional effort tier this override applies to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ContextEffort>,
    /// Optional token-based auto-compact threshold (`4_000..=2_000_000`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_threshold_tokens: Option<u64>,
    /// Optional token-based auto-clear threshold (`4_000..=2_000_000`).
    /// Must be strictly greater than `auto_compact_threshold_tokens` (`Auto-Clear > Auto-Compact`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_clear_threshold_tokens: Option<u64>,
}

/// Effective resolved token thresholds for a `(model, task, effort)` context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedTokenThresholds {
    pub auto_compact_threshold_tokens: Option<u64>,
    pub auto_clear_threshold_tokens: Option<u64>,
}

/// Task profile used by `recommended_context_window_k_tokens` to auto-size context windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextTaskKind {
    Quick,
    Standard,
    DeepResearch,
    LongSession,
}

/// Effort tier used by `recommended_context_window_k_tokens` to auto-size context windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextEffort {
    Low,
    Medium,
    High,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoClearTrigger {
    AfterTaskHandoff,
    #[serde(rename = "at_95_full")]
    At95PctFull,
    AfterIdleMinutes(u32),
    ManualOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextAction {
    None,
    Compact,
    ClearWithHandoff,
}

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

impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            auto_compact_enabled: false,
            auto_compact_threshold_pct: DEFAULT_AUTO_COMPACT_THRESHOLD_PCT,
            auto_clear_enabled: false,
            auto_clear_trigger: AutoClearTrigger::AfterTaskHandoff,
            context_window_k_tokens: None,
            compact_rearm_pct: None,
            compaction_model: None,
            compaction_max_output_tokens: None,
            auto_compact_threshold_tokens: None,
            auto_clear_threshold_tokens: None,
            auto_clear_threshold_pct: None,
            auto_select_window: None,
            warm_cache_compact_ttl_secs: None,
            warm_cache_min_tokens: None,
            threshold_overrides: Vec::new(),
        }
    }
}

fn is_valid_model_id(model: &str) -> bool {
    let trimmed = model.trim();
    !trimmed.is_empty()
        && trimmed == model
        && trimmed.len() <= MAX_COMPACTION_MODEL_LEN
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b.is_ascii_whitespace())
}

fn clamp_token_threshold_pair(
    compact: Option<u64>,
    clear: Option<u64>,
) -> (Option<u64>, Option<u64>) {
    let mut compact = compact.map(|t| t.clamp(MIN_THRESHOLD_TOKENS, MAX_THRESHOLD_TOKENS));
    let mut clear = clear.map(|t| t.clamp(MIN_THRESHOLD_TOKENS, MAX_THRESHOLD_TOKENS));
    if let (Some(compact_tokens), Some(clear_tokens)) = (compact, clear)
        && clear_tokens <= compact_tokens
    {
        if compact_tokens >= MAX_THRESHOLD_TOKENS {
            compact = Some(MAX_THRESHOLD_TOKENS - 1);
            clear = Some(MAX_THRESHOLD_TOKENS);
        } else {
            clear = Some(compact_tokens + 1);
        }
    }
    (compact, clear)
}

impl ContextThresholdOverride {
    fn matches(
        &self,
        model: Option<&str>,
        task: Option<ContextTaskKind>,
        effort: Option<ContextEffort>,
    ) -> bool {
        self.model.as_deref().is_none_or(|m| model == Some(m))
            && self.task.is_none_or(|t| task == Some(t))
            && self.effort.is_none_or(|e| effort == Some(e))
    }

    fn specificity_key(&self) -> (u8, u8) {
        let count = u8::from(self.model.is_some())
            + u8::from(self.task.is_some())
            + u8::from(self.effort.is_some());
        let rank = (u8::from(self.model.is_some()) << 2)
            | (u8::from(self.task.is_some()) << 1)
            | u8::from(self.effort.is_some());
        (count, rank)
    }

    fn selector_key(&self) -> (Option<&str>, Option<ContextTaskKind>, Option<ContextEffort>) {
        (self.model.as_deref(), self.task, self.effort)
    }
}

impl ContextPolicy {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(MIN_AUTO_COMPACT_THRESHOLD_PCT..=MAX_AUTO_COMPACT_THRESHOLD_PCT)
            .contains(&self.auto_compact_threshold_pct)
            || self.context_window_k_tokens.is_some_and(|size| {
                !(MIN_CONTEXT_WINDOW_K_TOKENS..=MAX_CONTEXT_WINDOW_K_TOKENS).contains(&size)
            })
        {
            return Err("threshold must be 50..=95 percent and window must be 8..=2000 K tokens");
        }
        if self.auto_clear_trigger == AutoClearTrigger::AfterIdleMinutes(0) {
            return Err("idle trigger must allow at least one minute");
        }
        if let Some(rearm) = self.compact_rearm_pct
            && (rearm < MIN_COMPACT_REARM_PCT || rearm >= self.auto_compact_threshold_pct)
        {
            return Err("compact_rearm_pct must be 30..auto_compact_threshold_pct");
        }
        if let Some(max_out) = self.compaction_max_output_tokens
            && !(MIN_COMPACTION_MAX_OUTPUT_TOKENS..=MAX_COMPACTION_MAX_OUTPUT_TOKENS)
                .contains(&max_out)
        {
            return Err("compaction_max_output_tokens must be 256..=8192");
        }
        if let Some(model) = self.compaction_model.as_deref() {
            if !is_valid_model_id(model) {
                return Err("compaction_model must be a valid non-empty model identifier");
            }
            if crate::native_harness::is_forbidden_model(model) {
                return Err("compaction_model is forbidden");
            }
        }
        if let Some(compact_tokens) = self.auto_compact_threshold_tokens
            && !(MIN_THRESHOLD_TOKENS..=MAX_THRESHOLD_TOKENS).contains(&compact_tokens)
        {
            return Err("auto_compact_threshold_tokens must be 4000..=2000000");
        }
        if let Some(clear_tokens) = self.auto_clear_threshold_tokens {
            if !(MIN_THRESHOLD_TOKENS..=MAX_THRESHOLD_TOKENS).contains(&clear_tokens) {
                return Err("auto_clear_threshold_tokens must be 4000..=2000000");
            }
            if let Some(compact_tokens) = self.auto_compact_threshold_tokens
                && clear_tokens <= compact_tokens
            {
                return Err(
                    "auto_clear_threshold_tokens must be greater than auto_compact_threshold_tokens",
                );
            }
        }
        if let Some(clear_pct) = self.auto_clear_threshold_pct {
            if !(MIN_AUTO_CLEAR_THRESHOLD_PCT..=MAX_AUTO_CLEAR_THRESHOLD_PCT).contains(&clear_pct) {
                return Err("auto_clear_threshold_pct must be 55..=99");
            }
            if clear_pct <= self.auto_compact_threshold_pct {
                return Err(
                    "auto_clear_threshold_pct must be greater than auto_compact_threshold_pct",
                );
            }
        }
        if let Some(ttl_secs) = self.warm_cache_compact_ttl_secs
            && !(MIN_WARM_CACHE_TTL_SECS..=MAX_WARM_CACHE_TTL_SECS).contains(&ttl_secs)
        {
            return Err("warm_cache_compact_ttl_secs must be 60..=3600");
        }
        if let Some(min_tokens) = self.warm_cache_min_tokens
            && !(MIN_WARM_CACHE_MIN_TOKENS..=MAX_THRESHOLD_TOKENS).contains(&min_tokens)
        {
            return Err("warm_cache_min_tokens must be 1..=2000000");
        }
        if self.threshold_overrides.len() > MAX_THRESHOLD_OVERRIDES {
            return Err("threshold_overrides exceeds maximum allowed rules");
        }
        for (idx, ov) in self.threshold_overrides.iter().enumerate() {
            if ov.model.is_none() && ov.task.is_none() && ov.effort.is_none() {
                return Err("threshold_override must specify at least one of model, task, or effort");
            }
            if ov.auto_compact_threshold_tokens.is_none()
                && ov.auto_clear_threshold_tokens.is_none()
            {
                return Err("threshold_override must specify at least one token threshold");
            }
            if let Some(model) = ov.model.as_deref()
                && !is_valid_model_id(model)
            {
                return Err("threshold_override model must be a valid non-empty model identifier");
            }
            if let Some(compact_tokens) = ov.auto_compact_threshold_tokens
                && !(MIN_THRESHOLD_TOKENS..=MAX_THRESHOLD_TOKENS).contains(&compact_tokens)
            {
                return Err("auto_compact_threshold_tokens must be 4000..=2000000");
            }
            if let Some(clear_tokens) = ov.auto_clear_threshold_tokens
                && !(MIN_THRESHOLD_TOKENS..=MAX_THRESHOLD_TOKENS).contains(&clear_tokens)
            {
                return Err("auto_clear_threshold_tokens must be 4000..=2000000");
            }
            let effective_compact = ov
                .auto_compact_threshold_tokens
                .or(self.auto_compact_threshold_tokens);
            let effective_clear = ov
                .auto_clear_threshold_tokens
                .or(self.auto_clear_threshold_tokens);
            if let (Some(compact_tokens), Some(clear_tokens)) = (effective_compact, effective_clear)
                && clear_tokens <= compact_tokens
            {
                return Err(
                    "auto_clear_threshold_tokens must be greater than auto_compact_threshold_tokens",
                );
            }
            let key = ov.selector_key();
            if self.threshold_overrides[..idx]
                .iter()
                .any(|prev| prev.selector_key() == key)
            {
                return Err("duplicate threshold_override selector");
            }
        }
        Ok(())
    }

    pub fn clamped(&self) -> Self {
        let mut out = self.clone();
        out.auto_compact_threshold_pct = out
            .auto_compact_threshold_pct
            .clamp(MIN_AUTO_COMPACT_THRESHOLD_PCT, MAX_AUTO_COMPACT_THRESHOLD_PCT);
        out.context_window_k_tokens = out
            .context_window_k_tokens
            .map(|size| size.clamp(MIN_CONTEXT_WINDOW_K_TOKENS, MAX_CONTEXT_WINDOW_K_TOKENS));
        out.compact_rearm_pct = out.compact_rearm_pct.map(|rearm| {
            rearm.clamp(
                MIN_COMPACT_REARM_PCT,
                out.auto_compact_threshold_pct.saturating_sub(1),
            )
        });
        out.compaction_max_output_tokens = out.compaction_max_output_tokens.map(|max_out| {
            max_out.clamp(
                MIN_COMPACTION_MAX_OUTPUT_TOKENS,
                MAX_COMPACTION_MAX_OUTPUT_TOKENS,
            )
        });
        let (global_compact, global_clear) = clamp_token_threshold_pair(
            out.auto_compact_threshold_tokens,
            out.auto_clear_threshold_tokens,
        );
        out.auto_compact_threshold_tokens = global_compact;
        out.auto_clear_threshold_tokens = global_clear;
        out.auto_clear_threshold_pct = out.auto_clear_threshold_pct.map(|pct| {
            let min_clear = out
                .auto_compact_threshold_pct
                .saturating_add(1)
                .max(MIN_AUTO_CLEAR_THRESHOLD_PCT);
            pct.clamp(min_clear, MAX_AUTO_CLEAR_THRESHOLD_PCT)
        });
        out.warm_cache_compact_ttl_secs = out
            .warm_cache_compact_ttl_secs
            .map(|ttl| ttl.clamp(MIN_WARM_CACHE_TTL_SECS, MAX_WARM_CACHE_TTL_SECS));
        out.warm_cache_min_tokens = out
            .warm_cache_min_tokens
            .map(|tokens| tokens.clamp(MIN_WARM_CACHE_MIN_TOKENS, MAX_THRESHOLD_TOKENS));
        out.threshold_overrides.truncate(MAX_THRESHOLD_OVERRIDES);
        for ov in &mut out.threshold_overrides {
            let (ov_compact, ov_clear) = clamp_token_threshold_pair(
                ov.auto_compact_threshold_tokens,
                ov.auto_clear_threshold_tokens,
            );
            ov.auto_compact_threshold_tokens = ov_compact;
            ov.auto_clear_threshold_tokens = ov_clear;
            match (
                ov.auto_compact_threshold_tokens,
                ov.auto_clear_threshold_tokens,
            ) {
                (Some(c), None) => {
                    if let Some(gc) = out.auto_clear_threshold_tokens
                        && gc <= c
                    {
                        if gc <= MIN_THRESHOLD_TOKENS {
                            ov.auto_compact_threshold_tokens = Some(MIN_THRESHOLD_TOKENS);
                            ov.auto_clear_threshold_tokens = Some(MIN_THRESHOLD_TOKENS + 1);
                        } else {
                            ov.auto_compact_threshold_tokens = Some(gc - 1);
                        }
                    }
                }
                (None, Some(cl)) => {
                    if let Some(gc) = out.auto_compact_threshold_tokens
                        && cl <= gc
                    {
                        if gc >= MAX_THRESHOLD_TOKENS {
                            ov.auto_compact_threshold_tokens = Some(MAX_THRESHOLD_TOKENS - 1);
                            ov.auto_clear_threshold_tokens = Some(MAX_THRESHOLD_TOKENS);
                        } else {
                            ov.auto_clear_threshold_tokens = Some(gc + 1);
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Resolve effective `(auto_compact_threshold_tokens, auto_clear_threshold_tokens)` for a
    /// specific `(model, task, effort)` context.
    ///
    /// Selects the single most-specific matching rule in `threshold_overrides` (highest count of
    /// matching selectors, breaking ties by `model > task > effort`), falling back to global
    /// thresholds for any omitted field.
    pub fn resolve_token_thresholds(
        &self,
        model: Option<&str>,
        task: Option<ContextTaskKind>,
        effort: Option<ContextEffort>,
    ) -> ResolvedTokenThresholds {
        let best = self
            .threshold_overrides
            .iter()
            .filter(|ov| ov.matches(model, task, effort))
            .max_by_key(|ov| ov.specificity_key());
        match best {
            Some(ov) => ResolvedTokenThresholds {
                auto_compact_threshold_tokens: ov
                    .auto_compact_threshold_tokens
                    .or(self.auto_compact_threshold_tokens),
                auto_clear_threshold_tokens: ov
                    .auto_clear_threshold_tokens
                    .or(self.auto_clear_threshold_tokens),
            },
            None => ResolvedTokenThresholds {
                auto_compact_threshold_tokens: self.auto_compact_threshold_tokens,
                auto_clear_threshold_tokens: self.auto_clear_threshold_tokens,
            },
        }
    }

    /// Build an effective `ContextPolicy` specialized for `(model, task, effort, model_max_tokens)`,
    /// applying matching per-model/per-task/per-effort token threshold overrides and (when
    /// `auto_select_window == Some(true)` and `context_window_k_tokens` is `None`) auto-selecting
    /// the recommended context window.
    pub fn effective_for_context(
        &self,
        model: Option<&str>,
        task: Option<ContextTaskKind>,
        effort: Option<ContextEffort>,
        model_max_tokens: u64,
    ) -> Self {
        let resolved = self.resolve_token_thresholds(model, task, effort);
        let mut effective = self.clone();
        effective.auto_compact_threshold_tokens = resolved.auto_compact_threshold_tokens;
        effective.auto_clear_threshold_tokens = resolved.auto_clear_threshold_tokens;
        effective.threshold_overrides.clear();
        if effective.auto_select_window == Some(true)
            && effective.context_window_k_tokens.is_none()
            && let (Some(task), Some(effort)) = (task, effort)
        {
            effective.context_window_k_tokens =
                recommended_context_window_k_tokens(task, model_max_tokens, effort);
        }
        effective
    }

    /// Return the effective warm-cache TTL in seconds, falling back to
    /// [`DEFAULT_WARM_CACHE_TTL_SECS`].
    pub fn effective_warm_cache_compact_ttl_secs(&self) -> u64 {
        self.warm_cache_compact_ttl_secs
            .unwrap_or(DEFAULT_WARM_CACHE_TTL_SECS)
    }

    /// Return the effective warm-cache minimum token floor, falling back to
    /// [`DEFAULT_WARM_CACHE_MIN_TOKENS`].
    pub fn effective_warm_cache_min_tokens(&self) -> u64 {
        self.warm_cache_min_tokens
            .unwrap_or(DEFAULT_WARM_CACHE_MIN_TOKENS)
    }

    /// Return the effective context window in tokens, capped by `model_max_tokens`.
    /// Missing model capacity (`0`) yields `None`.
    pub fn effective_window_tokens(&self, model_max_tokens: u64) -> Option<u64> {
        if model_max_tokens == 0 {
            return None;
        }
        let window = self
            .clamped()
            .context_window_k_tokens
            .map_or(model_max_tokens, |size| {
                (u64::from(size) * TOKENS_PER_K).min(model_max_tokens)
            });
        (window > 0).then_some(window)
    }

    /// Compute percentage against the configured window, capped at the model limit.
    /// Missing model capacity is represented by zero and does not yield a reading.
    pub fn usage_pct(&self, used_tokens: u64, model_max_tokens: u64) -> Option<u8> {
        let window = self.effective_window_tokens(model_max_tokens)?;
        let pct = (u128::from(used_tokens) * PERCENT_SCALE).checked_div(u128::from(window))?;
        Some(pct.min(MAX_USAGE_PCT) as u8)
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
    if policy.validate().is_err() {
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

/// Token-aware context action evaluation with strict `Auto-Clear > Auto-Compact` precedence.
///
/// Evaluates configurable token thresholds (`auto_clear_threshold_tokens`,
/// `auto_compact_threshold_tokens`) alongside percentage thresholds (`auto_clear_threshold_pct`,
/// `auto_compact_threshold_pct`) and trigger conditions. Explicit token thresholds still work when
/// `model_max_tokens` is unknown (`0`), while percentage thresholds safely skip when unknown.
pub fn evaluate_context_action_for_tokens(
    policy: &ContextPolicy,
    used_tokens: u64,
    model_max_tokens: u64,
    idle_minutes: u32,
    task_handoff_complete: bool,
    hysteresis: &mut CompactionHysteresis,
) -> ContextAction {
    if policy.validate().is_err() {
        return ContextAction::None;
    }
    let usage_pct = policy.usage_pct(used_tokens, model_max_tokens);
    if let Some(rearm_pct) = policy.compact_rearm_pct {
        let should_rearm = if let Some(limit) = policy.auto_compact_threshold_tokens {
            // Never rearm while still at/above the token compact threshold; rearm once
            // usage drops to or below `rearm_pct`% of the compact token threshold.
            used_tokens < limit
                && u128::from(used_tokens) * PERCENT_SCALE
                    <= u128::from(limit) * u128::from(rearm_pct)
        } else {
            usage_pct.is_some_and(|pct| pct <= rearm_pct)
        };
        if should_rearm {
            hysteresis.armed = true;
        }
    }
    if policy.auto_clear_enabled {
        let token_clear = policy
            .auto_clear_threshold_tokens
            .is_some_and(|limit| used_tokens >= limit);
        let pct_clear = policy
            .auto_clear_threshold_pct
            .is_some_and(|limit| usage_pct.is_some_and(|u| u >= limit));
        let trigger_clear = match policy.auto_clear_trigger {
            AutoClearTrigger::AfterTaskHandoff => task_handoff_complete,
            AutoClearTrigger::At95PctFull => {
                usage_pct.is_some_and(|u| u >= AUTO_CLEAR_AT_95_THRESHOLD_PCT)
            }
            AutoClearTrigger::AfterIdleMinutes(minutes) => idle_minutes >= minutes,
            AutoClearTrigger::ManualOnly => false,
        };
        if token_clear || pct_clear || trigger_clear {
            hysteresis.armed = true;
            return ContextAction::ClearWithHandoff;
        }
    }
    if policy.auto_compact_enabled {
        let compact_hit = if let Some(limit) = policy.auto_compact_threshold_tokens {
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
/// and optional auto-selected context windows before evaluating with strict
/// `Auto-Clear > Auto-Compact` precedence.
#[allow(clippy::too_many_arguments)]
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
    if policy.validate().is_err() {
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
    let effective_pct =
        (base_pct + effort_delta).clamp(MIN_RECOMMENDED_WINDOW_PCT, MAX_RECOMMENDED_WINDOW_PCT)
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
    if !is_continue_mode || policy.validate().is_err() {
        return false;
    }
    let ttl = policy.effective_warm_cache_compact_ttl_secs();
    let min_tokens = policy.effective_warm_cache_min_tokens();
    next_run_gap_secs > ttl && current_tokens >= min_tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_defaults_and_range_boundaries() {
        let default = ContextPolicy::default();
        assert_eq!(default.auto_compact_threshold_pct, 85);
        assert_eq!(default.context_window_k_tokens, None);
        assert_eq!(default.compact_rearm_pct, None);
        assert_eq!(default.compaction_model, None);
        assert_eq!(default.compaction_max_output_tokens, None);
        assert_eq!(default.validate(), Ok(()));
        for (threshold, window, expected_threshold, expected_window) in
            [(0, 0, 50, 8), (255, u32::MAX, 95, 2000)]
        {
            let policy = ContextPolicy {
                auto_compact_threshold_pct: threshold,
                context_window_k_tokens: Some(window),
                ..default.clone()
            };
            assert!(policy.validate().is_err());
            let clamped = policy.clamped();
            assert_eq!(clamped.validate(), Ok(()));
            assert_eq!(clamped.auto_compact_threshold_pct, expected_threshold);
            assert_eq!(clamped.context_window_k_tokens, Some(expected_window));
        }
        assert!(
            ContextPolicy {
                auto_clear_trigger: AutoClearTrigger::AfterIdleMinutes(0),
                ..default
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn usage_respects_configured_and_model_limits() {
        let default = ContextPolicy::default();
        let custom = ContextPolicy {
            context_window_k_tokens: Some(32),
            ..default.clone()
        };
        assert_eq!(default.usage_pct(30_400, 64_000), Some(47));
        assert_eq!(custom.usage_pct(30_400, 64_000), Some(95));
        assert_eq!(custom.usage_pct(30_400, 16_000), Some(100));
        assert_eq!(custom.usage_pct(1, 0), None);
        assert_eq!(default.usage_pct(u64::MAX, u64::MAX), Some(100));
    }

    #[test]
    fn evaluates_clear_triggers_and_compact_precedence() {
        use AutoClearTrigger::*;
        use ContextAction::*;
        let enabled = ContextPolicy {
            auto_clear_enabled: true,
            auto_compact_enabled: true,
            ..ContextPolicy::default()
        };
        for (trigger, usage, idle, handoff, expected) in [
            (AfterTaskHandoff, 100, 60, false, Compact),
            (AfterTaskHandoff, 10, 0, true, ClearWithHandoff),
            (At95PctFull, 94, 60, true, Compact),
            (At95PctFull, 95, 0, false, ClearWithHandoff),
            (AfterIdleMinutes(30), 84, 29, true, None),
            (AfterIdleMinutes(30), 95, 30, false, ClearWithHandoff),
            (ManualOnly, 84, 60, true, None),
            (ManualOnly, 85, 60, true, Compact),
        ] {
            let policy = ContextPolicy {
                auto_clear_trigger: trigger,
                ..enabled.clone()
            };
            assert_eq!(
                evaluate_context_action(&policy, Some(usage), idle, handoff),
                expected
            );
        }
        assert_eq!(
            evaluate_context_action(&ContextPolicy::default(), Some(100), 60, true),
            None
        );
        let disabled_clear = ContextPolicy {
            auto_clear_enabled: false,
            ..enabled
        };
        assert_eq!(
            evaluate_context_action(&disabled_clear, Some(85), 60, true),
            Compact
        );
    }

    #[test]
    fn unknown_usage_pct_never_triggers_clear_or_compact() {
        use AutoClearTrigger::*;
        let enabled = ContextPolicy {
            auto_clear_enabled: true,
            auto_compact_enabled: true,
            ..ContextPolicy::default()
        };
        for trigger in [
            AfterTaskHandoff,
            At95PctFull,
            AfterIdleMinutes(1),
            ManualOnly,
        ] {
            let policy = ContextPolicy {
                auto_clear_trigger: trigger,
                ..enabled.clone()
            };
            assert_eq!(
                evaluate_context_action(&policy, None, 60, true),
                ContextAction::None
            );
            assert_eq!(
                evaluate_context_action(&policy, policy.usage_pct(10_000, 0), 60, true),
                ContextAction::None
            );
        }
    }

    #[test]
    fn hysteresis_deadband_prevents_repeated_compaction_until_rearmed() {
        let policy = ContextPolicy {
            auto_compact_enabled: true,
            auto_compact_threshold_pct: 85,
            compact_rearm_pct: Some(65),
            ..ContextPolicy::default()
        };
        assert_eq!(policy.validate(), Ok(()));
        let mut hyst = CompactionHysteresis::armed();

        // Below threshold -> None, remains armed.
        assert_eq!(
            evaluate_context_action_with_hysteresis(&policy, Some(84), 0, false, &mut hyst),
            ContextAction::None
        );
        assert!(hyst.is_armed());

        // Crosses upper threshold -> Compact fires and disarms latch.
        assert_eq!(
            evaluate_context_action_with_hysteresis(&policy, Some(85), 0, false, &mut hyst),
            ContextAction::Compact
        );
        assert!(!hyst.is_armed());

        // Staying at/above threshold or hovering in deadband (66..=85) does NOT re-fire.
        for pct in [88, 85, 75, 66, 86] {
            assert_eq!(
                evaluate_context_action_with_hysteresis(&policy, Some(pct), 0, false, &mut hyst),
                ContextAction::None,
                "pct={pct}"
            );
            assert!(!hyst.is_armed());
        }

        // Dropping to/below compact_rearm_pct rearms the latch.
        assert_eq!(
            evaluate_context_action_with_hysteresis(&policy, Some(65), 0, false, &mut hyst),
            ContextAction::None
        );
        assert!(hyst.is_armed());

        // Next crossing of upper threshold fires Compact again.
        assert_eq!(
            evaluate_context_action_with_hysteresis(&policy, Some(86), 0, false, &mut hyst),
            ContextAction::Compact
        );
        assert!(!hyst.is_armed());
    }

    #[test]
    fn validates_compaction_offload_model_tokens_and_rearm_bounds() {
        let base = ContextPolicy::default();

        // Valid cheap/local compaction offload settings.
        let valid = ContextPolicy {
            compact_rearm_pct: Some(65),
            compaction_model: Some("bonsai-2.5-27b".into()),
            compaction_max_output_tokens: Some(1024),
            ..base.clone()
        };
        assert_eq!(valid.validate(), Ok(()));

        // Forbidden model rejected fail-closed.
        let forbidden = ContextPolicy {
            compaction_model: Some("gemini-4-carbon".into()),
            ..base.clone()
        };
        assert!(forbidden.validate().is_err());

        // Blank / whitespace model rejected.
        for bad_model in ["", "   ", " bonsai-2.5-27b", "bad model"] {
            let p = ContextPolicy {
                compaction_model: Some(bad_model.into()),
                ..base.clone()
            };
            assert!(p.validate().is_err(), "model={bad_model:?}");
        }

        // Rearm watermark out of range (below 30 or >= threshold) rejected.
        for bad_rearm in [0, 29, 85, 95] {
            let p = ContextPolicy {
                compact_rearm_pct: Some(bad_rearm),
                ..base.clone()
            };
            assert!(p.validate().is_err(), "rearm={bad_rearm}");
            assert_eq!(p.clamped().validate(), Ok(()));
        }

        // Compaction max output tokens out of 256..=8192 rejected.
        for bad_tokens in [0, 255, 8193, 100_000] {
            let p = ContextPolicy {
                compaction_max_output_tokens: Some(bad_tokens),
                ..base.clone()
            };
            assert!(p.validate().is_err(), "tokens={bad_tokens}");
            assert_eq!(p.clamped().validate(), Ok(()));
        }

        // Legacy JSON without new optional fields still deserializes cleanly.
        let legacy_json = r#"{"auto_compact_enabled":true,"auto_compact_threshold_pct":85,"auto_clear_enabled":false,"auto_clear_trigger":"after_task_handoff","context_window_k_tokens":null}"#;
        let parsed: ContextPolicy = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.compact_rearm_pct, None);
        assert_eq!(parsed.compaction_model, None);
        assert_eq!(parsed.compaction_max_output_tokens, None);
        assert_eq!(parsed.validate(), Ok(()));
    }

    #[test]
    fn clamp_max_output_tokens_respects_window_headroom_and_bounds() {
        let default = ContextPolicy::default();
        let custom = ContextPolicy {
            context_window_k_tokens: Some(32),
            ..default.clone()
        };

        // Plenty of headroom: requested value passes through unchanged.
        assert_eq!(
            clamp_max_output_tokens(&default, 4096, 10_000, 64_000, 512),
            Some(4096)
        );

        // High-fill thread: clamped to remaining headroom (32_000 - 30_000 - 500 = 1500).
        assert_eq!(
            clamp_max_output_tokens(&custom, 4096, 30_000, 128_000, 500),
            Some(1500)
        );

        // Model limit smaller than configured window: model limit wins (16_000 - 15_000 - 200 = 800).
        assert_eq!(
            clamp_max_output_tokens(&custom, 4096, 15_000, 16_000, 200),
            Some(800)
        );

        // Window exhausted (exact or overflow): returns None fail-closed.
        assert_eq!(
            clamp_max_output_tokens(&custom, 4096, 31_500, 128_000, 500),
            None
        );
        assert_eq!(
            clamp_max_output_tokens(&custom, 4096, 40_000, 128_000, 500),
            None
        );

        // Unknown model window (0): passes requested through unchanged.
        assert_eq!(
            clamp_max_output_tokens(&custom, 4096, 10_000, 0, 500),
            Some(4096)
        );

        // Zero requested max_tokens: returns None.
        assert_eq!(clamp_max_output_tokens(&default, 0, 1000, 64_000, 0), None);
    }

    #[test]
    fn token_and_clear_pct_thresholds_validate_and_clamp() {
        let base = ContextPolicy::default();

        // Valid token thresholds with Auto-Clear > Auto-Compact.
        let valid = ContextPolicy {
            auto_compact_threshold_tokens: Some(80_000),
            auto_clear_threshold_tokens: Some(120_000),
            auto_clear_threshold_pct: Some(92),
            auto_select_window: Some(true),
            ..base.clone()
        };
        assert_eq!(valid.validate(), Ok(()));

        // Out-of-bounds token thresholds rejected, clamped restores validity.
        for bad in [0, 3_999, 2_000_001, u64::MAX] {
            let p1 = ContextPolicy {
                auto_compact_threshold_tokens: Some(bad),
                ..base.clone()
            };
            assert!(p1.validate().is_err(), "compact_tokens={bad}");
            assert_eq!(p1.clamped().validate(), Ok(()));

            let p2 = ContextPolicy {
                auto_clear_threshold_tokens: Some(bad),
                ..base.clone()
            };
            assert!(p2.validate().is_err(), "clear_tokens={bad}");
            assert_eq!(p2.clamped().validate(), Ok(()));
        }

        // Auto-Clear <= Auto-Compact token threshold rejected; clamped enforces strict >.
        for (compact, clear) in [(100_000, 100_000), (120_000, 80_000), (2_000_000, 2_000_000)] {
            let p = ContextPolicy {
                auto_compact_threshold_tokens: Some(compact),
                auto_clear_threshold_tokens: Some(clear),
                ..base.clone()
            };
            assert!(p.validate().is_err());
            let clamped = p.clamped();
            assert_eq!(clamped.validate(), Ok(()));
            assert!(
                clamped.auto_clear_threshold_tokens.unwrap()
                    > clamped.auto_compact_threshold_tokens.unwrap()
            );
        }

        // auto_clear_threshold_pct must be 55..=99 and > auto_compact_threshold_pct (85).
        for bad_pct in [0, 54, 85, 100, 255] {
            let p = ContextPolicy {
                auto_clear_threshold_pct: Some(bad_pct),
                ..base.clone()
            };
            assert!(p.validate().is_err(), "clear_pct={bad_pct}");
            let clamped = p.clamped();
            assert_eq!(clamped.validate(), Ok(()));
            assert!(clamped.auto_clear_threshold_pct.unwrap() > clamped.auto_compact_threshold_pct);
        }

        // Legacy JSON still defaults new fields to None.
        let legacy_json = r#"{"auto_compact_enabled":true,"auto_compact_threshold_pct":85,"auto_clear_enabled":false,"auto_clear_trigger":"after_task_handoff","context_window_k_tokens":null}"#;
        let parsed: ContextPolicy = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.auto_compact_threshold_tokens, None);
        assert_eq!(parsed.auto_clear_threshold_tokens, None);
        assert_eq!(parsed.auto_clear_threshold_pct, None);
        assert_eq!(parsed.auto_select_window, None);
    }

    #[test]
    fn evaluate_context_action_for_tokens_enforces_clear_over_compact_precedence() {
        let policy = ContextPolicy {
            auto_compact_enabled: true,
            auto_compact_threshold_pct: 80,
            auto_clear_enabled: true,
            auto_clear_trigger: AutoClearTrigger::ManualOnly,
            auto_compact_threshold_tokens: Some(60_000),
            auto_clear_threshold_tokens: Some(100_000),
            compact_rearm_pct: Some(50),
            ..ContextPolicy::default()
        };
        let mut hyst = CompactionHysteresis::armed();

        // Below both thresholds -> None.
        assert_eq!(
            evaluate_context_action_for_tokens(&policy, 50_000, 200_000, 0, false, &mut hyst),
            ContextAction::None
        );

        // At compact threshold -> Compact, disarms hysteresis.
        assert_eq!(
            evaluate_context_action_for_tokens(&policy, 60_000, 200_000, 0, false, &mut hyst),
            ContextAction::Compact
        );
        assert!(!hyst.is_armed());
        assert_eq!(
            evaluate_context_action_for_tokens(&policy, 80_000, 200_000, 0, false, &mut hyst),
            ContextAction::None
        );

        // Dropping to <= 50% of compact token threshold (30_000) rearms hysteresis.
        assert_eq!(
            evaluate_context_action_for_tokens(&policy, 30_000, 200_000, 0, false, &mut hyst),
            ContextAction::None
        );
        assert!(hyst.is_armed());

        // At clear threshold -> ClearWithHandoff overrides compact and rearms hysteresis.
        assert_eq!(
            evaluate_context_action_for_tokens(&policy, 100_000, 200_000, 0, false, &mut hyst),
            ContextAction::ClearWithHandoff
        );
        assert!(hyst.is_armed());

        // Works even when model_max_tokens is unknown (0) using explicit token thresholds.
        assert_eq!(
            evaluate_context_action_for_tokens(&policy, 105_000, 0, 0, false, &mut hyst),
            ContextAction::ClearWithHandoff
        );
        assert_eq!(
            evaluate_context_action_for_tokens(&policy, 65_000, 0, 0, false, &mut hyst),
            ContextAction::Compact
        );

        // Configurable auto_clear_threshold_pct overrides compact in both evaluators.
        let pct_policy = ContextPolicy {
            auto_compact_enabled: true,
            auto_compact_threshold_pct: 80,
            auto_clear_enabled: true,
            auto_clear_trigger: AutoClearTrigger::ManualOnly,
            auto_clear_threshold_pct: Some(90),
            ..ContextPolicy::default()
        };
        let mut pct_hyst = CompactionHysteresis::armed();
        assert_eq!(
            evaluate_context_action_with_hysteresis(&pct_policy, Some(85), 0, false, &mut pct_hyst),
            ContextAction::Compact
        );
        assert_eq!(
            evaluate_context_action_with_hysteresis(&pct_policy, Some(90), 0, false, &mut pct_hyst),
            ContextAction::ClearWithHandoff
        );
        assert_eq!(
            evaluate_context_action_for_tokens(&pct_policy, 90_000, 100_000, 0, false, &mut pct_hyst),
            ContextAction::ClearWithHandoff
        );
    }

    #[test]
    fn recommended_context_window_k_tokens_scales_by_task_model_and_effort() {
        // Unknown or sub-minimum model capacity -> None.
        assert_eq!(
            recommended_context_window_k_tokens(ContextTaskKind::Standard, 0, ContextEffort::Medium),
            None
        );
        assert_eq!(
            recommended_context_window_k_tokens(
                ContextTaskKind::Standard,
                4_000,
                ContextEffort::High
            ),
            None
        );

        // 200K model scales monotonically across tasks and effort.
        let quick_low = recommended_context_window_k_tokens(
            ContextTaskKind::Quick,
            200_000,
            ContextEffort::Low,
        )
        .unwrap();
        let quick_med = recommended_context_window_k_tokens(
            ContextTaskKind::Quick,
            200_000,
            ContextEffort::Medium,
        )
        .unwrap();
        let std_med = recommended_context_window_k_tokens(
            ContextTaskKind::Standard,
            200_000,
            ContextEffort::Medium,
        )
        .unwrap();
        let std_high = recommended_context_window_k_tokens(
            ContextTaskKind::Standard,
            200_000,
            ContextEffort::High,
        )
        .unwrap();
        let deep_max = recommended_context_window_k_tokens(
            ContextTaskKind::DeepResearch,
            200_000,
            ContextEffort::Max,
        )
        .unwrap();
        let long_max = recommended_context_window_k_tokens(
            ContextTaskKind::LongSession,
            200_000,
            ContextEffort::Max,
        )
        .unwrap();

        assert_eq!(quick_low, 30);
        assert_eq!(quick_med, 50);
        assert_eq!(std_med, 100);
        assert_eq!(std_high, 130);
        assert_eq!(deep_max, 200);
        assert_eq!(long_max, 200);

        // Huge model capacity clamps to policy 2000 K ceiling and stays valid.
        let huge = recommended_context_window_k_tokens(
            ContextTaskKind::LongSession,
            10_000_000,
            ContextEffort::Max,
        )
        .unwrap();
        assert_eq!(huge, 2000);
        let p = ContextPolicy {
            context_window_k_tokens: Some(huge),
            ..ContextPolicy::default()
        };
        assert_eq!(p.validate(), Ok(()));

        // Small 16K model never exceeds model capacity and stays >= 8K.
        let small = recommended_context_window_k_tokens(
            ContextTaskKind::Quick,
            16_000,
            ContextEffort::Low,
        )
        .unwrap();
        assert_eq!(small, 8);
    }

    #[test]
    fn warm_cache_compact_defaults_bounds_and_decision_helper() {
        let default = ContextPolicy::default();
        assert_eq!(default.warm_cache_compact_ttl_secs, None);
        assert_eq!(default.warm_cache_min_tokens, None);
        assert_eq!(
            default.effective_warm_cache_compact_ttl_secs(),
            DEFAULT_WARM_CACHE_TTL_SECS
        );
        assert_eq!(
            default.effective_warm_cache_min_tokens(),
            DEFAULT_WARM_CACHE_MIN_TOKENS
        );
        assert_eq!(DEFAULT_WARM_CACHE_TTL_SECS, 300);
        assert_eq!(MIN_WARM_CACHE_TTL_SECS, 60);
        assert_eq!(MAX_WARM_CACHE_TTL_SECS, 3600);
        assert_eq!(DEFAULT_WARM_CACHE_MIN_TOKENS, 20_000);

        // Non-continue schedules never warm-compact even with huge gap and token count.
        assert!(!should_warm_cache_compact(
            false,
            MAX_WARM_CACHE_TTL_SECS,
            DEFAULT_WARM_CACHE_MIN_TOKENS * 5,
            &default
        ));

        // Gap equal to TTL (cache still warm at next run) -> false; strictly greater -> true.
        assert!(!should_warm_cache_compact(
            true,
            DEFAULT_WARM_CACHE_TTL_SECS,
            DEFAULT_WARM_CACHE_MIN_TOKENS,
            &default
        ));
        assert!(should_warm_cache_compact(
            true,
            DEFAULT_WARM_CACHE_TTL_SECS + 1,
            DEFAULT_WARM_CACHE_MIN_TOKENS,
            &default
        ));

        // Below token floor -> false; at or above floor -> true.
        assert!(!should_warm_cache_compact(
            true,
            DEFAULT_WARM_CACHE_TTL_SECS + 1,
            DEFAULT_WARM_CACHE_MIN_TOKENS - 1,
            &default
        ));

        // Custom valid TTL and token floor boundaries (60..=3600).
        for ttl in [MIN_WARM_CACHE_TTL_SECS, MAX_WARM_CACHE_TTL_SECS] {
            let custom = ContextPolicy {
                warm_cache_compact_ttl_secs: Some(ttl),
                warm_cache_min_tokens: Some(50_000),
                ..default.clone()
            };
            assert_eq!(custom.validate(), Ok(()));
            assert!(!should_warm_cache_compact(true, ttl, 50_000, &custom));
            assert!(!should_warm_cache_compact(true, ttl + 1, 49_999, &custom));
            assert!(should_warm_cache_compact(true, ttl + 1, 50_000, &custom));
        }

        // Out-of-range TTL and min_tokens fail validation, fail closed in decision helper,
        // and recover cleanly via clamped().
        for bad_ttl in [0, MIN_WARM_CACHE_TTL_SECS - 1, MAX_WARM_CACHE_TTL_SECS + 1, u64::MAX] {
            let p = ContextPolicy {
                warm_cache_compact_ttl_secs: Some(bad_ttl),
                ..default.clone()
            };
            assert!(p.validate().is_err(), "ttl={bad_ttl}");
            assert!(!should_warm_cache_compact(true, 10_000, 100_000, &p));
            let clamped = p.clamped();
            assert_eq!(clamped.validate(), Ok(()));
            let clamped_ttl = clamped.warm_cache_compact_ttl_secs.unwrap();
            assert!((MIN_WARM_CACHE_TTL_SECS..=MAX_WARM_CACHE_TTL_SECS).contains(&clamped_ttl));
        }
        for bad_min in [0, MAX_THRESHOLD_TOKENS + 1] {
            let p = ContextPolicy {
                warm_cache_min_tokens: Some(bad_min),
                ..default.clone()
            };
            assert!(p.validate().is_err(), "min_tokens={bad_min}");
            assert!(!should_warm_cache_compact(true, 10_000, 100_000, &p));
            assert_eq!(p.clamped().validate(), Ok(()));
        }

        // Legacy JSON without warm-cache fields deserializes with None defaults.
        let legacy_json = r#"{"auto_compact_enabled":true,"auto_compact_threshold_pct":85,"auto_clear_enabled":false,"auto_clear_trigger":"after_task_handoff","context_window_k_tokens":null}"#;
        let parsed: ContextPolicy = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.warm_cache_compact_ttl_secs, None);
        assert_eq!(parsed.warm_cache_min_tokens, None);
        assert!(parsed.threshold_overrides.is_empty());
    }

    #[test]
    fn threshold_overrides_validate_and_clamp_strict_clear_gt_compact() {
        let base = ContextPolicy {
            auto_compact_threshold_tokens: Some(80_000),
            auto_clear_threshold_tokens: Some(120_000),
            ..ContextPolicy::default()
        };

        // Valid per-model, per-task, per-effort, and combined overrides.
        let valid = ContextPolicy {
            threshold_overrides: vec![
                ContextThresholdOverride {
                    model: Some("claude-opus-4-6".into()),
                    task: None,
                    effort: None,
                    auto_compact_threshold_tokens: Some(100_000),
                    auto_clear_threshold_tokens: Some(160_000),
                },
                ContextThresholdOverride {
                    model: None,
                    task: Some(ContextTaskKind::DeepResearch),
                    effort: Some(ContextEffort::High),
                    auto_compact_threshold_tokens: Some(90_000),
                    auto_clear_threshold_tokens: None, // inherits global 120_000 (> 90_000)
                },
                ContextThresholdOverride {
                    model: Some("claude-opus-4-6".into()),
                    task: Some(ContextTaskKind::Quick),
                    effort: Some(ContextEffort::Low),
                    auto_compact_threshold_tokens: Some(30_000),
                    auto_clear_threshold_tokens: Some(50_000),
                },
            ],
            ..base.clone()
        };
        assert_eq!(valid.validate(), Ok(()));

        // Missing selector fails closed.
        let no_selector = ContextPolicy {
            threshold_overrides: vec![ContextThresholdOverride {
                model: None,
                task: None,
                effort: None,
                auto_compact_threshold_tokens: Some(50_000),
                auto_clear_threshold_tokens: Some(90_000),
            }],
            ..base.clone()
        };
        assert!(no_selector.validate().is_err());

        // Missing thresholds fails closed.
        let no_thresholds = ContextPolicy {
            threshold_overrides: vec![ContextThresholdOverride {
                model: Some("claude-sonnet-4-6".into()),
                task: None,
                effort: None,
                auto_compact_threshold_tokens: None,
                auto_clear_threshold_tokens: None,
            }],
            ..base.clone()
        };
        assert!(no_thresholds.validate().is_err());

        // Invalid model identifier fails closed.
        for bad_model in ["", "   ", "bad model", " leadingspace"] {
            let bad = ContextPolicy {
                threshold_overrides: vec![ContextThresholdOverride {
                    model: Some(bad_model.into()),
                    task: None,
                    effort: None,
                    auto_compact_threshold_tokens: Some(50_000),
                    auto_clear_threshold_tokens: Some(90_000),
                }],
                ..base.clone()
            };
            assert!(bad.validate().is_err(), "model={bad_model:?}");
        }

        // Auto-Clear <= Auto-Compact within override fails closed; clamped restores strict >.
        for (compact, clear) in [
            (100_000, 100_000),
            (140_000, 90_000),
            (MAX_THRESHOLD_TOKENS, MAX_THRESHOLD_TOKENS),
        ] {
            let inverted = ContextPolicy {
                threshold_overrides: vec![ContextThresholdOverride {
                    model: Some("claude-sonnet-4-6".into()),
                    task: None,
                    effort: None,
                    auto_compact_threshold_tokens: Some(compact),
                    auto_clear_threshold_tokens: Some(clear),
                }],
                ..base.clone()
            };
            assert!(inverted.validate().is_err());
            let clamped = inverted.clamped();
            assert_eq!(clamped.validate(), Ok(()));
            let ov = &clamped.threshold_overrides[0];
            assert!(
                ov.auto_clear_threshold_tokens.unwrap()
                    > ov.auto_compact_threshold_tokens.unwrap()
            );
        }

        // Partial override conflicting with global fallback fails closed; clamped restores validity.
        let partial_compact_too_high = ContextPolicy {
            auto_compact_threshold_tokens: None,
            auto_clear_threshold_tokens: Some(MIN_THRESHOLD_TOKENS),
            threshold_overrides: vec![ContextThresholdOverride {
                model: None,
                task: Some(ContextTaskKind::Standard),
                effort: None,
                auto_compact_threshold_tokens: Some(10_000),
                auto_clear_threshold_tokens: None,
            }],
            ..ContextPolicy::default()
        };
        assert!(partial_compact_too_high.validate().is_err());
        assert_eq!(partial_compact_too_high.clamped().validate(), Ok(()));

        let partial_clear_too_low = ContextPolicy {
            auto_compact_threshold_tokens: Some(MAX_THRESHOLD_TOKENS),
            auto_clear_threshold_tokens: None,
            threshold_overrides: vec![ContextThresholdOverride {
                model: None,
                task: None,
                effort: Some(ContextEffort::Max),
                auto_compact_threshold_tokens: None,
                auto_clear_threshold_tokens: Some(100_000),
            }],
            ..ContextPolicy::default()
        };
        assert!(partial_clear_too_low.validate().is_err());
        assert_eq!(partial_clear_too_low.clamped().validate(), Ok(()));

        // Duplicate selector fails closed.
        let duplicate = ContextPolicy {
            threshold_overrides: vec![
                ContextThresholdOverride {
                    model: Some("claude-opus-4-6".into()),
                    task: Some(ContextTaskKind::Standard),
                    effort: None,
                    auto_compact_threshold_tokens: Some(70_000),
                    auto_clear_threshold_tokens: Some(110_000),
                },
                ContextThresholdOverride {
                    model: Some("claude-opus-4-6".into()),
                    task: Some(ContextTaskKind::Standard),
                    effort: None,
                    auto_compact_threshold_tokens: Some(75_000),
                    auto_clear_threshold_tokens: Some(115_000),
                },
            ],
            ..base.clone()
        };
        assert!(duplicate.validate().is_err());

        // Exceeding MAX_THRESHOLD_OVERRIDES fails closed and clamped truncates.
        let too_many = ContextPolicy {
            threshold_overrides: (0..=MAX_THRESHOLD_OVERRIDES)
                .map(|i| ContextThresholdOverride {
                    model: Some(format!("model-{i}")),
                    task: None,
                    effort: None,
                    auto_compact_threshold_tokens: Some(50_000),
                    auto_clear_threshold_tokens: Some(90_000),
                })
                .collect(),
            ..base
        };
        assert!(too_many.validate().is_err());
        let clamped_many = too_many.clamped();
        assert_eq!(clamped_many.threshold_overrides.len(), MAX_THRESHOLD_OVERRIDES);
        assert_eq!(clamped_many.validate(), Ok(()));
    }

    #[test]
    fn threshold_overrides_resolve_by_specificity_and_evaluate_clear_over_compact() {
        let policy = ContextPolicy {
            auto_compact_enabled: true,
            auto_clear_enabled: true,
            auto_clear_trigger: AutoClearTrigger::ManualOnly,
            auto_compact_threshold_tokens: Some(80_000),
            auto_clear_threshold_tokens: Some(120_000),
            threshold_overrides: vec![
                ContextThresholdOverride {
                    model: None,
                    task: None,
                    effort: Some(ContextEffort::Low),
                    auto_compact_threshold_tokens: Some(40_000),
                    auto_clear_threshold_tokens: Some(60_000),
                },
                ContextThresholdOverride {
                    model: None,
                    task: Some(ContextTaskKind::DeepResearch),
                    effort: None,
                    auto_compact_threshold_tokens: Some(100_000),
                    auto_clear_threshold_tokens: Some(150_000),
                },
                ContextThresholdOverride {
                    model: Some("claude-opus-4-6".into()),
                    task: None,
                    effort: None,
                    auto_compact_threshold_tokens: Some(110_000),
                    auto_clear_threshold_tokens: None, // inherits global 120_000
                },
                ContextThresholdOverride {
                    model: Some("claude-opus-4-6".into()),
                    task: Some(ContextTaskKind::DeepResearch),
                    effort: Some(ContextEffort::Max),
                    auto_compact_threshold_tokens: Some(140_000),
                    auto_clear_threshold_tokens: Some(180_000),
                },
            ],
            ..ContextPolicy::default()
        };
        assert_eq!(policy.validate(), Ok(()));

        // Unmatched context uses global thresholds.
        assert_eq!(
            policy.resolve_token_thresholds(
                Some("gpt-5"),
                Some(ContextTaskKind::Standard),
                Some(ContextEffort::Medium)
            ),
            ResolvedTokenThresholds {
                auto_compact_threshold_tokens: Some(80_000),
                auto_clear_threshold_tokens: Some(120_000),
            }
        );

        // Effort-only match.
        assert_eq!(
            policy.resolve_token_thresholds(
                Some("gpt-5"),
                Some(ContextTaskKind::Standard),
                Some(ContextEffort::Low)
            ),
            ResolvedTokenThresholds {
                auto_compact_threshold_tokens: Some(40_000),
                auto_clear_threshold_tokens: Some(60_000),
            }
        );

        // Model-only beats task-only and effort-only on tie (1 selector each: model > task > effort).
        assert_eq!(
            policy.resolve_token_thresholds(
                Some("claude-opus-4-6"),
                Some(ContextTaskKind::DeepResearch),
                Some(ContextEffort::Low)
            ),
            ResolvedTokenThresholds {
                auto_compact_threshold_tokens: Some(110_000),
                auto_clear_threshold_tokens: Some(120_000),
            }
        );

        // 3-selector exact match wins over all lower-specificity rules.
        assert_eq!(
            policy.resolve_token_thresholds(
                Some("claude-opus-4-6"),
                Some(ContextTaskKind::DeepResearch),
                Some(ContextEffort::Max)
            ),
            ResolvedTokenThresholds {
                auto_compact_threshold_tokens: Some(140_000),
                auto_clear_threshold_tokens: Some(180_000),
            }
        );

        // Context-aware evaluation enforces Auto-Clear > Auto-Compact per override.
        let mut hyst = CompactionHysteresis::armed();
        assert_eq!(
            evaluate_context_action_for_context(
                &policy,
                Some("claude-opus-4-6"),
                Some(ContextTaskKind::DeepResearch),
                Some(ContextEffort::Max),
                139_999,
                200_000,
                0,
                false,
                &mut hyst,
            ),
            ContextAction::None
        );
        assert_eq!(
            evaluate_context_action_for_context(
                &policy,
                Some("claude-opus-4-6"),
                Some(ContextTaskKind::DeepResearch),
                Some(ContextEffort::Max),
                140_000,
                200_000,
                0,
                false,
                &mut hyst,
            ),
            ContextAction::Compact
        );
        assert_eq!(
            evaluate_context_action_for_context(
                &policy,
                Some("claude-opus-4-6"),
                Some(ContextTaskKind::DeepResearch),
                Some(ContextEffort::Max),
                180_000,
                200_000,
                0,
                false,
                &mut hyst,
            ),
            ContextAction::ClearWithHandoff
        );

        // Invalid policy fails closed to ContextAction::None.
        let mut invalid = policy;
        invalid.auto_clear_threshold_tokens = Some(50_000);
        assert_eq!(
            evaluate_context_action_for_context(
                &invalid,
                Some("claude-opus-4-6"),
                Some(ContextTaskKind::DeepResearch),
                Some(ContextEffort::Max),
                190_000,
                200_000,
                0,
                false,
                &mut hyst,
            ),
            ContextAction::None
        );
    }

    #[test]
    fn auto_select_window_by_model_task_and_effort_in_effective_policy() {
        let policy = ContextPolicy {
            auto_compact_enabled: true,
            auto_compact_threshold_pct: 80,
            auto_clear_enabled: true,
            auto_clear_trigger: AutoClearTrigger::ManualOnly,
            auto_clear_threshold_pct: Some(90),
            auto_select_window: Some(true),
            ..ContextPolicy::default()
        };

        // Quick + Low on 200K model selects 30K window -> 24K triggers Compact, 27K triggers Clear.
        let quick_low = policy.effective_for_context(
            Some("claude-sonnet-4-6"),
            Some(ContextTaskKind::Quick),
            Some(ContextEffort::Low),
            200_000,
        );
        assert_eq!(quick_low.context_window_k_tokens, Some(30));

        let mut hyst = CompactionHysteresis::armed();
        assert_eq!(
            evaluate_context_action_for_context(
                &policy,
                Some("claude-sonnet-4-6"),
                Some(ContextTaskKind::Quick),
                Some(ContextEffort::Low),
                24_000,
                200_000,
                0,
                false,
                &mut hyst,
            ),
            ContextAction::Compact
        );
        assert_eq!(
            evaluate_context_action_for_context(
                &policy,
                Some("claude-sonnet-4-6"),
                Some(ContextTaskKind::Quick),
                Some(ContextEffort::Low),
                27_000,
                200_000,
                0,
                false,
                &mut hyst,
            ),
            ContextAction::ClearWithHandoff
        );

        // DeepResearch + High on 200K model selects 180K window -> 27K is well below Compact.
        let deep_high = policy.effective_for_context(
            Some("claude-opus-4-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::High),
            200_000,
        );
        assert_eq!(deep_high.context_window_k_tokens, Some(180));
        assert_eq!(
            evaluate_context_action_for_context(
                &policy,
                Some("claude-opus-4-6"),
                Some(ContextTaskKind::DeepResearch),
                Some(ContextEffort::High),
                27_000,
                200_000,
                0,
                false,
                &mut hyst,
            ),
            ContextAction::None
        );

        // Explicit context_window_k_tokens is never overwritten by auto_select_window.
        let pinned = ContextPolicy {
            context_window_k_tokens: Some(64),
            ..policy
        };
        assert_eq!(
            pinned
                .effective_for_context(
                    Some("claude-opus-4-6"),
                    Some(ContextTaskKind::DeepResearch),
                    Some(ContextEffort::Max),
                    200_000,
                )
                .context_window_k_tokens,
            Some(64)
        );
    }

    #[test]
    fn context_policy_threshold_overrides_persistence_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "fw-context-policy-roundtrip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = crate::threads::ThreadStore::open(&dir).unwrap();
        let policy = ContextPolicy {
            auto_compact_enabled: true,
            auto_compact_threshold_pct: 80,
            auto_clear_enabled: true,
            auto_clear_trigger: AutoClearTrigger::ManualOnly,
            auto_compact_threshold_tokens: Some(75_000),
            auto_clear_threshold_tokens: Some(125_000),
            auto_clear_threshold_pct: Some(92),
            auto_select_window: Some(true),
            threshold_overrides: vec![
                ContextThresholdOverride {
                    model: Some("claude-opus-4-6".into()),
                    task: Some(ContextTaskKind::DeepResearch),
                    effort: Some(ContextEffort::High),
                    auto_compact_threshold_tokens: Some(120_000),
                    auto_clear_threshold_tokens: Some(170_000),
                },
                ContextThresholdOverride {
                    model: None,
                    task: Some(ContextTaskKind::Quick),
                    effort: Some(ContextEffort::Low),
                    auto_compact_threshold_tokens: Some(30_000),
                    auto_clear_threshold_tokens: Some(50_000),
                },
            ],
            ..ContextPolicy::default()
        };

        let saved = store.set_context_policy(policy.clone()).unwrap();
        assert_eq!(saved, policy);

        // Reopen store to verify disk persistence round-trip.
        let reopened = crate::threads::ThreadStore::open(&dir).unwrap();
        assert_eq!(reopened.context_policy().unwrap(), policy);

        // Invalid override (clear <= compact) fails closed and does not overwrite persisted state.
        let mut invalid = policy.clone();
        invalid.threshold_overrides[0].auto_clear_threshold_tokens = Some(120_000);
        assert!(reopened.set_context_policy(invalid).is_err());
        assert_eq!(reopened.context_policy().unwrap(), policy);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
