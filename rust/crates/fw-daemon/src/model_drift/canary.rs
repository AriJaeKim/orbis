//! Layer 2: anomaly-triggered, token-capped micro-canaries.
//!
//! There are no periodic benchmarks. A canary is only considered while a
//! model is already `Degraded` or `Throttled` from passive telemetry, and only
//! when the per-model cooldown and daily budget allow it. Grading is an exact,
//! deterministic structural check: no LLM judge, no extra tokens.
//!
//! The default runner is [`UnconfiguredCanaryRunner`], which fails closed: it
//! never reports a pass, so an unconfigured daemon cannot fake a recovery.

use super::config::{
    DriftConfig, MAX_CANARIES_PER_DAY_PER_MODEL, MAX_CANARY_TOKENS, MIN_CANARY_COOLDOWN_SECS,
    MS_PER_DAY,
};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};

const MS_PER_SEC: i64 = 1000;
/// Tool name the canary asks the model to emit.
pub const CANARY_TOOL_NAME: &str = "fw_canary";
/// Upper bound on canary response bytes the grader will parse.
pub const MAX_CANARY_RESPONSE_BYTES: usize = 1024;
pub(super) const NONCE_HEX_LEN: usize = 12;
const OPERAND_MODULUS: u32 = 1000;

/// One micro-canary request handed to a [`CanaryRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanaryProbe {
    pub provider: String,
    pub model: String,
    pub nonce: String,
    pub a: u32,
    pub b: u32,
    /// Conservative upper bound on the prompt's token count.
    pub prompt_tokens: u32,
    /// Hard output ceiling (`MAX_CANARY_TOKENS - prompt_tokens`); the runner
    /// must pass it to the provider as its `max_output_tokens`.
    pub max_output_tokens: u32,
    pub prompt: String,
}

/// Worst-case prompt token bound: one token per byte. No tokenizer can emit
/// more tokens than bytes, so this holds for any model, including JSON and
/// symbol-heavy text that tokenizes poorly.
#[must_use]
pub fn estimate_prompt_tokens(prompt: &str) -> u32 {
    u32::try_from(prompt.len()).unwrap_or(u32::MAX)
}

/// Output budget left once the prompt is paid for, so prompt + output never
/// exceeds [`MAX_CANARY_TOKENS`]. `None` (fail closed) when no output fits.
#[must_use]
pub fn output_budget(prompt_tokens: u32) -> Option<u32> {
    let left = MAX_CANARY_TOKENS.saturating_sub(prompt_tokens);
    (left > 0).then_some(left)
}

impl CanaryProbe {
    /// Build a deterministic probe for `key` and its `attempt` number. Fails
    /// closed (`None`) when the bounded prompt leaves no output budget.
    #[must_use]
    pub fn new(provider: &str, model: &str, key: &str, attempt: u64) -> Option<Self> {
        let digest = blake3::hash(format!("{key}#{attempt}").as_bytes());
        let bytes = digest.as_bytes();
        let nonce: String = hex::encode(bytes).chars().take(NONCE_HEX_LEN).collect();
        let a = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % OPERAND_MODULUS;
        let b = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) % OPERAND_MODULUS;
        // Ultra-compact (about 80 bytes) so the one-token-per-byte bound still
        // leaves room for the reply within `MAX_CANARY_TOKENS`.
        let prompt = format!(
            "JSON only, S={a}+{b}: {{\"tool\":\"{CANARY_TOOL_NAME}\",\"args\":{{\"nonce\":\"{nonce}\",\"sum\":S}}}}"
        );
        let prompt_tokens = estimate_prompt_tokens(&prompt);
        let max_output_tokens = output_budget(prompt_tokens)?;
        Some(Self {
            provider: provider.to_owned(),
            model: model.to_owned(),
            nonce,
            a,
            b,
            prompt_tokens,
            max_output_tokens,
            prompt,
        })
    }
}

/// Raw provider reply to a canary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanaryResponse {
    pub text: String,
    /// Total tokens billed for the probe (prompt + output), as reported.
    pub tokens_used: u32,
}

/// Why a runner could not run a canary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanaryError {
    /// No runner is configured; fail closed.
    Unconfigured,
    /// The provider could not be reached.
    Unavailable,
}

/// Executes one micro-canary against a provider. Implementations must pass
/// `probe.max_output_tokens` to the provider and must never fabricate a response.
pub trait CanaryRunner: Send + Sync {
    fn run(&self, probe: &CanaryProbe) -> Result<CanaryResponse, CanaryError>;
}

/// Default runner: always [`CanaryError::Unconfigured`]. Never a pass.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnconfiguredCanaryRunner;

impl CanaryRunner for UnconfiguredCanaryRunner {
    fn run(&self, _probe: &CanaryProbe) -> Result<CanaryResponse, CanaryError> {
        Err(CanaryError::Unconfigured)
    }
}

/// Persisted outcome kind of the last canary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanaryResult {
    Pass,
    Fail,
    Unconfigured,
    Unavailable,
}

/// Exact-grade a canary reply. Returns `Err(code)` on any mismatch.
pub fn grade(probe: &CanaryProbe, resp: &CanaryResponse) -> Result<(), &'static str> {
    // `tokens_used` is prompt + output; the ceiling is a total budget.
    if resp.tokens_used > MAX_CANARY_TOKENS {
        return Err("token_cap_exceeded");
    }
    let text = resp.text.trim();
    if text.is_empty() {
        return Err("empty_response");
    }
    let limits = Limits {
        max_bytes: MAX_CANARY_RESPONSE_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(text.as_bytes(), limits).map_err(|_| "invalid_json")?;
    let obj = value.as_object().ok_or("not_object")?;
    if obj.len() != 2 || obj.get("tool").and_then(|v| v.as_str()) != Some(CANARY_TOOL_NAME) {
        return Err("schema_mismatch");
    }
    let args = obj
        .get("args")
        .and_then(|v| v.as_object())
        .ok_or("schema_mismatch")?;
    if args.len() != 2 || args.get("nonce").and_then(|v| v.as_str()) != Some(probe.nonce.as_str()) {
        return Err("nonce_mismatch");
    }
    let expected = u64::from(probe.a) + u64::from(probe.b);
    if args.get("sum").and_then(serde_json::Value::as_u64) != Some(expected) {
        return Err("wrong_answer");
    }
    Ok(())
}

/// Audit trail of one `(provider, model, task_kind)`'s canaries. Budget and
/// cooldown live in [`CanaryBudget`], keyed per `(provider, model)`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanaryLedger {
    pub tokens_spent: u64,
    pub passes: u32,
    pub failures: u32,
    /// Deterministic probe nonce, scoped to this model and task kind.
    #[serde(default)]
    pub canary_id: Option<String>,
    /// UTC epoch milliseconds of the recorded probe, never inferred from another task's budget.
    #[serde(default)]
    pub last_checked_at: Option<i64>,
    pub last_result: Option<CanaryResult>,
    pub last_fail_code: Option<String>,
}

/// Cooldown and daily allowance of one `(provider, model)`, shared by every
/// task kind and never dropped when a task-kind telemetry bucket is evicted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanaryBudget {
    pub day_bucket: i64,
    pub count_today: u32,
    pub attempts_total: u64,
    pub last_attempt_ms: Option<i64>,
}

/// Why a canary was not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanarySkip {
    Disabled,
    Healthy,
    Cooldown,
    DailyCap,
    /// The bounded prompt leaves no output tokens within the total budget.
    TokenBudget,
    /// The clock moved to an earlier UTC day than the persisted budget day;
    /// fail closed rather than grant a fresh daily allowance.
    ClockRegression,
}

/// Cooldown actually enforced: the configured value, never below the floor.
#[must_use]
pub fn effective_cooldown_ms(cfg: &DriftConfig) -> i64 {
    let secs = cfg.canary_cooldown_secs.max(MIN_CANARY_COOLDOWN_SECS);
    i64::try_from(secs)
        .unwrap_or(i64::MAX)
        .saturating_mul(MS_PER_SEC)
}

impl CanaryBudget {
    /// Reset the daily count only when the UTC day moves strictly forward.
    /// Returns `false` (leaving the count untouched) when `now_ms` falls on an
    /// earlier day than the persisted bucket.
    fn roll_day(&mut self, now_ms: i64) -> bool {
        let bucket = now_ms.div_euclid(MS_PER_DAY);
        if bucket < self.day_bucket {
            return false;
        }
        if bucket > self.day_bucket {
            self.day_bucket = bucket;
            self.count_today = 0;
        }
        true
    }

    /// Check cooldown and the daily cap, both clamped to the hard limits.
    pub fn gate(&mut self, cfg: &DriftConfig, now_ms: i64) -> Result<(), CanarySkip> {
        if !self.roll_day(now_ms) {
            return Err(CanarySkip::ClockRegression);
        }
        if self
            .last_attempt_ms
            .is_some_and(|last| now_ms.saturating_sub(last) < effective_cooldown_ms(cfg))
        {
            return Err(CanarySkip::Cooldown);
        }
        let cap = cfg.max_canaries_per_day.min(MAX_CANARIES_PER_DAY_PER_MODEL);
        if self.count_today >= cap {
            return Err(CanarySkip::DailyCap);
        }
        Ok(())
    }

    /// Claim a slot before running, so concurrent turns cannot double-fire.
    pub fn reserve(&mut self, now_ms: i64) -> u64 {
        // `gate` already rejected a backward day; never reset here either.
        self.roll_day(now_ms);
        self.count_today = self.count_today.saturating_add(1);
        self.attempts_total = self.attempts_total.saturating_add(1);
        self.last_attempt_ms = Some(now_ms);
        self.attempts_total
    }

    /// Return a slot that spent nothing (unconfigured runner); the cooldown
    /// still applies.
    pub fn release(&mut self) {
        self.count_today = self.count_today.saturating_sub(1);
    }
}

impl CanaryLedger {
    /// Record the result of one canary.
    pub fn settle(&mut self, result: CanaryResult, tokens: u32, fail_code: Option<&str>) {
        self.tokens_spent = self.tokens_spent.saturating_add(u64::from(tokens));
        self.last_result = Some(result);
        self.last_fail_code = fail_code.map(str::to_owned);
        match result {
            CanaryResult::Pass => self.passes = self.passes.saturating_add(1),
            CanaryResult::Fail => self.failures = self.failures.saturating_add(1),
            CanaryResult::Unconfigured | CanaryResult::Unavailable => {}
        }
    }
}
