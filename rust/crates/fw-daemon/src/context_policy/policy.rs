use super::*;

use serde::{Deserialize, Serialize};

const POLICY_SCHEMA: u8 = 2;
const CLAUDE_COMPACT_TOKENS: u64 = 155_000;
const GEMINI_COMPACT_TOKENS: u64 = 250_000;

const MAX_USAGE_PCT: u128 = 100;

/// Settings shared by the daemon and its context controls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct ContextPolicy {
    #[serde(default = "current_schema", deserialize_with = "read_schema")]
    pub schema_version: u8,
    pub auto_compact_enabled: bool,
    pub auto_compact_threshold_pct: u8,
    pub auto_clear_enabled: bool,
    pub auto_clear_trigger: AutoClearTrigger,
    #[serde(default)]
    pub auto_bookmark_enabled: bool,
    #[serde(default)]
    pub auto_restore_enabled: bool,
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
    /// `auto_clear_threshold_tokens > auto_compact_threshold_tokens`.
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

pub use fw_contract::thread_profile::AutoClearTrigger;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextAction {
    None,
    Compact,
    ClearWithHandoff,
}

// Before v2, false flags were omitted. Keep those omissions off on read.
// New settings always write both flags, including explicit opt-outs.
impl Serialize for ContextPolicy {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ContextPolicy::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for ContextPolicy {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let mut fields = serde_json::Map::<String, serde_json::Value>::deserialize(d)?;
        if fields
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            == Some(POLICY_SCHEMA.into())
        {
            for flag in ["auto_bookmark_enabled", "auto_restore_enabled"] {
                fields.entry(flag).or_insert(serde_json::Value::Bool(true));
            }
        }
        Self::deserialize(serde_json::Value::Object(fields)).map_err(serde::de::Error::custom)
    }
}

fn current_schema() -> u8 {
    POLICY_SCHEMA
}
fn read_schema<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    match u8::deserialize(d)? {
        1 | POLICY_SCHEMA => Ok(POLICY_SCHEMA),
        _ => Err(serde::de::Error::custom(
            "unsupported context policy schema",
        )),
    }
}

impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            schema_version: POLICY_SCHEMA,
            auto_compact_enabled: true,
            auto_compact_threshold_pct: DEFAULT_AUTO_COMPACT_THRESHOLD_PCT,
            auto_clear_enabled: true,
            auto_clear_trigger: AutoClearTrigger::AfterTaskHandoff,
            auto_bookmark_enabled: true,
            auto_restore_enabled: true,
            custom_bookmark_md_path: None,
            context_window_k_tokens: None,
            compact_rearm_pct: Some(60),
            compaction_model: None,
            model_overrides: Vec::new(),
            compaction_max_output_tokens: None,
            auto_compact_threshold_tokens: None,
            auto_clear_threshold_tokens: None,
            auto_clear_threshold_pct: Some(AUTO_CLEAR_AT_95_THRESHOLD_PCT),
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
        }
        if effective.auto_compact_threshold_tokens.is_none()
            && effective.auto_compact_threshold_pct == DEFAULT_AUTO_COMPACT_THRESHOLD_PCT
            && effective.auto_select_window != Some(false)
        {
            let window = effective
                .effective_window_tokens(model_max_tokens)
                .unwrap_or(0);
            let cap = match model {
                Some(id) if id.starts_with("claude-") => Some(CLAUDE_COMPACT_TOKENS),
                Some(id) if id.starts_with("gemini-") => Some(GEMINI_COMPACT_TOKENS),
                _ => None,
            };
            effective.auto_compact_threshold_tokens = cap.filter(|&tokens| {
                u128::from(tokens) * 100
                    <= u128::from(window) * u128::from(DEFAULT_AUTO_COMPACT_THRESHOLD_PCT)
                    && effective
                        .auto_clear_threshold_tokens
                        .is_none_or(|clear| tokens < clear)
            });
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
