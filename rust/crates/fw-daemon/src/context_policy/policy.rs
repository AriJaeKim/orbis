use super::*;

use serde::{Deserialize, Serialize};

const MAX_USAGE_PCT: u128 = 100;

/// Settings shared by the daemon and its context controls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct ContextPolicy {
    #[serde(default = "legacy_schema", deserialize_with = "read_schema")]
    pub schema_version: u8,
    /// Omission retains the original audience ceilings and launch behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_profile: Option<BudgetProfile>,
    /// Explicit launch override, independent of the selected packet budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_cli: Option<bool>,
    pub auto_compact_enabled: bool,
    pub auto_compact_threshold_pct: u8,
    pub auto_clear_enabled: bool,
    pub auto_clear_trigger: AutoClearTrigger,
    #[serde(default)]
    pub auto_bookmark_enabled: bool,
    #[serde(default)]
    pub auto_restore_enabled: bool,
    // Runtime-only constraints follow the policy into every thread resolver.
    // Clients and persisted JSON can neither supply nor remove them.
    #[doc(hidden)]
    #[serde(skip)]
    pub managed_auto_clear: Option<bool>,
    #[doc(hidden)]
    #[serde(skip)]
    pub managed_auto_restore: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_bookmark_md_path: Option<String>,
    /// None selects the model's maximum.
    pub context_window_k_tokens: Option<u32>,
    /// Optional lower hysteresis watermark (`30..auto_compact_threshold_pct`).
    /// When set, compaction disarms after firing and only rearms once usage drops to or below
    /// this percentage, keeping threads append-only inside the deadband to preserve KV prefix caches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_rearm_pct: Option<u8>,
    /// Optional dedicated cheap/local model ID used for housekeeping compaction summaries.
    /// Rejects forbidden models fail-closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_model: Option<String>,
    /// Provider-specific models for background summarization. Foreground selection is independent.
    #[serde(
        default,
        rename = "modelOverrides",
        alias = "model_overrides",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub model_overrides: Vec<CompactionModelOverride>,
    /// Optional output token cap (`256..=8192`) for compaction summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_max_output_tokens: Option<u32>,
    /// Optional token-based auto-compact backstop threshold (`4_000..=2_000_000`).
    /// When set, `evaluate_context_action_for_tokens` uses this token ceiling instead of `auto_compact_threshold_pct`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_threshold_tokens: Option<u64>,
    /// Optional token threshold (`4_000..=2_000_000`) for automatic context clearing.
    /// Must precede `auto_compact_threshold_tokens` by at least 40,000 tokens
    /// (`auto_clear_threshold_tokens + 40_000 <= auto_compact_threshold_tokens`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_clear_threshold_tokens: Option<u64>,
    /// Optional configurable percentage threshold (`25..=94`) for automatic context clearing.
    /// Must be strictly less than `auto_compact_threshold_pct` (`Auto-Clear < Auto-Compact`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_clear_threshold_pct: Option<u8>,
    /// Optional opt-in flag to auto-select the optimal context window per task, model, and effort
    /// via `recommended_context_window_k_tokens` when `context_window_k_tokens` is `None`.
    /// Explicit false pauses profiles. Omission preserves legacy override behavior.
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
    /// `auto_clear_threshold_tokens + 40_000 <= auto_compact_threshold_tokens`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threshold_overrides: Vec<ContextThresholdOverride>,
}

/// Exact provider ID and the model to use for its background summaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompactionModelOverride {
    pub provider: String,
    pub model: String,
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
    /// Must satisfy `auto_clear_threshold_tokens + 40_000 <= auto_compact_threshold_tokens`.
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

pub use fw_contract::thread_profile::AutoClearTrigger;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextAction {
    None,
    Compact,
    ClearWithHandoff,
}

// The pre-v2 serializer skipped false values. Treat an absent version as
// v1 so that upgrading never turns a saved opt-out into permission to restore.
fn legacy_schema() -> u8 {
    1
}

impl Serialize for ContextPolicy {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ContextPolicy::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for ContextPolicy {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut fields = serde_json::Map::<String, serde_json::Value>::deserialize(d)?;
        if fields.get("schema_version").and_then(serde_json::Value::as_u64).is_some_and(|v| v >= 2) {
            for flag in ["auto_bookmark_enabled", "auto_restore_enabled"] {
                fields.entry(flag).or_insert(serde_json::Value::Bool(true));
            }
        }
        Self::deserialize(serde_json::Value::Object(fields)).map_err(serde::de::Error::custom)
    }
}

fn read_schema<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    match u8::deserialize(d)? {
        v @ (1 | 2 | POLICY_SCHEMA) => Ok(v),
        _ => Err(serde::de::Error::custom(
            "unsupported context policy schema",
        )),
    }
}

impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            schema_version: POLICY_SCHEMA,
            budget_profile: None,
            compact_cli: None,
            auto_compact_enabled: true,
            auto_compact_threshold_pct: DEFAULT_AUTO_COMPACT_THRESHOLD_PCT,
            auto_clear_enabled: true,
            auto_clear_trigger: AutoClearTrigger::AfterTaskHandoff,
            auto_bookmark_enabled: true,
            auto_restore_enabled: true,
            managed_auto_clear: None,
            managed_auto_restore: None,
            custom_bookmark_md_path: None,
            context_window_k_tokens: None,
            compact_rearm_pct: Some(60),
            compaction_model: None,
            model_overrides: Vec::new(),
            compaction_max_output_tokens: None,
            auto_compact_threshold_tokens: None,
            auto_clear_threshold_tokens: None,
            auto_clear_threshold_pct: Some(DEFAULT_AUTO_CLEAR_THRESHOLD_PCT),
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

impl CompactionModelOverride {
    fn validate(&self) -> Result<(), &'static str> {
        if !is_valid_model_id(&self.provider) || !is_valid_model_id(&self.model) {
            return Err("modelOverrides requires valid provider and model identifiers");
        }
        if crate::native_harness::is_forbidden_model(&self.model) {
            return Err("modelOverrides model is forbidden");
        }
        Ok(())
    }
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

/// First token count at which `pct` of `window` is reached.
fn pct_tokens(window: u64, pct: u8) -> u64 {
    (u128::from(window) * u128::from(pct)).div_ceil(PERCENT_SCALE) as u64
}

impl ContextPolicy {
    pub fn is_legacy_schema(&self) -> bool {
        self.schema_version < POLICY_SCHEMA
    }

    pub fn migrate_legacy(self) -> (Self, bool) {
        migrate_legacy_policy(self)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        self.validate_with_path(crate::threads::profile::validate_bookmark_path)
    }

    /// A configured copy may go offline without invalidating the stored policy.
    pub(crate) fn validate_persisted(&self) -> Result<(), &'static str> {
        self.validate_with_path(crate::threads::profile::validate_bookmark_path_syntax)
    }

    fn validate_with_path(
        &self,
        check_path: fn(&str) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        if let Some(profile) = self.budget_profile {
            profile.validate()?;
        }
        if !(MIN_AUTO_COMPACT_THRESHOLD_PCT..=MAX_AUTO_COMPACT_THRESHOLD_PCT)
            .contains(&self.auto_compact_threshold_pct)
            || self.context_window_k_tokens.is_some_and(|size| {
                !(MIN_CONTEXT_WINDOW_K_TOKENS..=MAX_CONTEXT_WINDOW_K_TOKENS).contains(&size)
            })
        {
            return Err("threshold must be 50..=95 percent and window must be 8..=2000 K tokens");
        }
        if let Some(path) = &self.custom_bookmark_md_path {
            check_path(path)?;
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
        if self.model_overrides.len() > MAX_COMPACTION_MODEL_OVERRIDES {
            return Err("modelOverrides exceeds maximum allowed rules");
        }
        for (index, model_override) in self.model_overrides.iter().enumerate() {
            model_override.validate()?;
            if self.model_overrides[..index]
                .iter()
                .any(|previous| previous.provider == model_override.provider)
            {
                return Err("modelOverrides provider must be unique");
            }
        }
        if let Some(compact_tokens) = self.auto_compact_threshold_tokens {
            if !(MIN_THRESHOLD_TOKENS..=MAX_THRESHOLD_TOKENS).contains(&compact_tokens) {
                return Err("auto_compact_threshold_tokens must be 4000..=2000000");
            }
            if let Some(win_k) = self.context_window_k_tokens
                && compact_tokens >= u64::from(win_k) * TOKENS_PER_K
            {
                return Err(
                    "auto_compact_threshold_tokens must be less than context_window_k_tokens",
                );
            }
        }
        if let Some(clear_tokens) = self.auto_clear_threshold_tokens {
            if !(MIN_THRESHOLD_TOKENS..=MAX_THRESHOLD_TOKENS).contains(&clear_tokens) {
                return Err("auto_clear_threshold_tokens must be 4000..=2000000");
            }
            if let Some(compact_tokens) = self.auto_compact_threshold_tokens
                && clear_tokens.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) > compact_tokens
            {
                return Err(
                    "auto_clear_threshold_tokens + 40000 must be <= auto_compact_threshold_tokens",
                );
            }
        }
        if let Some(clear_pct) = self.auto_clear_threshold_pct {
            if !(MIN_AUTO_CLEAR_THRESHOLD_PCT..=MAX_AUTO_CLEAR_THRESHOLD_PCT).contains(&clear_pct) {
                return Err("auto_clear_threshold_pct must be 25..=94");
            }
            if clear_pct >= self.auto_compact_threshold_pct {
                return Err(
                    "auto_clear_threshold_pct must be less than auto_compact_threshold_pct",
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
                return Err(
                    "threshold_override must specify at least one of model, task, or effort",
                );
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
            if let Some(compact_tokens) = ov.auto_compact_threshold_tokens {
                if !(MIN_THRESHOLD_TOKENS..=MAX_THRESHOLD_TOKENS).contains(&compact_tokens) {
                    return Err("auto_compact_threshold_tokens must be 4000..=2000000");
                }
                if let Some(win_k) = self.context_window_k_tokens
                    && compact_tokens >= u64::from(win_k) * TOKENS_PER_K
                {
                    return Err(
                        "auto_compact_threshold_tokens must be less than context_window_k_tokens",
                    );
                }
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
                && clear_tokens.saturating_add(MIN_CLEAR_COMPACT_HEADROOM_TOKENS) > compact_tokens
            {
                return Err(
                    "auto_clear_threshold_tokens + 40000 must be <= auto_compact_threshold_tokens",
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

    /// Clamps scalar range bounds only. Explicit clear/compact threshold pairs that violate
    /// `clear + 40_000 <= compact` or `clear_pct < compact_pct` are preserved untouched so
    /// [`Self::validate`] rejects them explicitly instead of silently rewriting them.
    pub fn clamped(&self) -> Self {
        let mut out = self.clone();
        out.auto_compact_threshold_pct = out.auto_compact_threshold_pct.clamp(
            MIN_AUTO_COMPACT_THRESHOLD_PCT,
            MAX_AUTO_COMPACT_THRESHOLD_PCT,
        );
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
        out.warm_cache_compact_ttl_secs = out
            .warm_cache_compact_ttl_secs
            .map(|ttl| ttl.clamp(MIN_WARM_CACHE_TTL_SECS, MAX_WARM_CACHE_TTL_SECS));
        out.warm_cache_min_tokens = out
            .warm_cache_min_tokens
            .map(|tokens| tokens.clamp(MIN_WARM_CACHE_MIN_TOKENS, MAX_THRESHOLD_TOKENS));
        out.threshold_overrides.truncate(MAX_THRESHOLD_OVERRIDES);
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
            .filter(|ov| self.auto_select_window != Some(false) && ov.matches(model, task, effort))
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
            if let Some(win_k) = effective.context_window_k_tokens {
                let max_below = (u64::from(win_k) * TOKENS_PER_K)
                    .saturating_sub(1)
                    .min(MAX_THRESHOLD_TOKENS);
                if max_below < MIN_THRESHOLD_TOKENS + MIN_CLEAR_COMPACT_HEADROOM_TOKENS {
                    // Compaction cannot leave 40K of headroom here, so clearing owns the window.
                    // Callers that find the clear blocked fall back to the saved compact switch.
                    if effective.auto_clear_enabled {
                        effective.auto_compact_enabled = false;
                        effective.auto_compact_threshold_tokens = None;
                    } else {
                        effective.auto_compact_threshold_tokens = effective
                            .auto_compact_threshold_tokens
                            .filter(|&compact| compact <= max_below);
                    }
                    effective.auto_clear_threshold_tokens =
                        effective.auto_clear_threshold_tokens.and_then(|clear| {
                            effective.clear_tokens_below(clear, max_below + 1, max_below)
                        });
                } else if let Some(compact) = effective.auto_compact_threshold_tokens
                    && compact > max_below
                {
                    effective.auto_compact_threshold_tokens = Some(max_below);
                    effective.auto_clear_threshold_tokens = effective
                        .auto_clear_threshold_tokens
                        .map(|clear| clear.min(max_below - MIN_CLEAR_COMPACT_HEADROOM_TOKENS));
                }
            }
        }
        if effective.auto_compact_threshold_tokens.is_none()
            && effective.auto_clear_threshold_tokens.is_none()
            && effective.auto_compact_threshold_pct == DEFAULT_AUTO_COMPACT_THRESHOLD_PCT
            && effective.auto_clear_threshold_pct == Some(DEFAULT_AUTO_CLEAR_THRESHOLD_PCT)
            && effective.auto_select_window != Some(false)
            && let Some(id) = model
            && let Some((default_clear, default_compact)) = provider_default_thresholds(id)
        {
            let window = effective
                .effective_window_tokens(model_max_tokens)
                .unwrap_or(0);
            if default_compact < window {
                effective.auto_clear_threshold_tokens = Some(default_clear);
                effective.auto_compact_threshold_tokens = Some(default_compact);
            }
        }
        effective
    }

    /// Fit an explicit clear limit below `backstop` in a known `window`. `None` defers to
    /// `auto_clear_threshold_pct`.
    fn clear_tokens_below(&self, clear: u64, window: u64, backstop: u64) -> Option<u64> {
        if clear <= backstop {
            Some(clear)
        } else if self.auto_clear_threshold_pct.is_some() {
            None
        } else {
            let default_clear = window * u64::from(DEFAULT_AUTO_CLEAR_THRESHOLD_PCT) / 100;
            Some(default_clear.min(backstop))
        }
    }

    /// Fit saved limits to the effective window so clearing always runs before compaction,
    /// including when one side is a token limit and the other a percentage. Limits that already
    /// fit, and limits for an unknown window, are unchanged.
    ///
    /// A compact limit at or beyond the window defers to `auto_compact_threshold_pct`. A clear
    /// limit that would run too late becomes an explicit token limit, even when only
    /// `auto_clear_threshold_pct` was saved.
    pub(crate) fn token_thresholds_within(&self, model_max_tokens: u64) -> ResolvedTokenThresholds {
        let saved = ResolvedTokenThresholds {
            auto_compact_threshold_tokens: self.auto_compact_threshold_tokens,
            auto_clear_threshold_tokens: self.auto_clear_threshold_tokens,
        };
        let Some(window) = self.effective_window_tokens(model_max_tokens) else {
            return saved;
        };
        let compact = saved.auto_compact_threshold_tokens.filter(|&c| c < window);
        let backstop = compact.unwrap_or_else(|| self.compact_pct_tokens(window));
        let pct_clear = self
            .auto_clear_threshold_pct
            .map(|pct| pct_tokens(window, pct));
        let clear = saved
            .auto_clear_threshold_tokens
            .or(pct_clear)
            .and_then(|clear| {
                let has_headroom =
                    backstop >= MIN_THRESHOLD_TOKENS + MIN_CLEAR_COMPACT_HEADROOM_TOKENS;
                let latest = if has_headroom {
                    backstop - MIN_CLEAR_COMPACT_HEADROOM_TOKENS
                } else {
                    backstop
                };
                if clear < window && (!self.auto_compact_enabled || clear <= latest) {
                    return saved.auto_clear_threshold_tokens;
                }
                Some(if has_headroom {
                    latest
                } else {
                    pct_clear
                        .unwrap_or_else(|| pct_tokens(window, DEFAULT_AUTO_CLEAR_THRESHOLD_PCT))
                        .min(backstop)
                })
            });
        ResolvedTokenThresholds {
            auto_compact_threshold_tokens: compact,
            auto_clear_threshold_tokens: clear,
        }
    }

    /// First token count at which `auto_compact_threshold_pct` of `window` is reached.
    pub(crate) fn compact_pct_tokens(&self, window: u64) -> u64 {
        pct_tokens(window, self.auto_compact_threshold_pct)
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

    /// Resolve only the background model: explicit override, provider rule, legacy default,
    /// then the current model. An explicit override cannot move data to a different provider.
    pub fn resolve_compaction_model<'a>(
        &'a self,
        provider: &str,
        main_model: &'a str,
        explicit: Option<&'a CompactionModelOverride>,
    ) -> Result<&'a str, &'static str> {
        if let Some(explicit) = explicit {
            explicit.validate()?;
            if explicit.provider != provider {
                return Err("explicit compaction override must match the current provider");
            }
            return Ok(&explicit.model);
        }
        let model = self
            .model_overrides
            .iter()
            .find(|rule| rule.provider == provider)
            .map(|rule| rule.model.as_str())
            .or(self.compaction_model.as_deref())
            .unwrap_or(main_model);
        if !is_valid_model_id(model) || crate::native_harness::is_forbidden_model(model) {
            return Err("background compaction model is invalid or forbidden");
        }
        Ok(model)
    }

    /// Return the effective context window in tokens, capped by `model_max_tokens`.
    /// Missing model capacity (`0`) yields `None`.
    pub fn effective_window_tokens(&self, model_max_tokens: u64) -> Option<u64> {
        if model_max_tokens == 0 {
            return None;
        }
        let window = self
            .context_window_k_tokens
            .map(|size| size.clamp(MIN_CONTEXT_WINDOW_K_TOKENS, MAX_CONTEXT_WINDOW_K_TOKENS))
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
