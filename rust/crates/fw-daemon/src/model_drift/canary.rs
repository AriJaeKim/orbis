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
const NONCE_HEX_LEN: usize = 12;
const OPERAND_MODULUS: u32 = 1000;

/// One micro-canary request handed to a [`CanaryRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanaryProbe {
    pub provider: String,
    pub model: String,
    pub nonce: String,
    pub a: u32,
    pub b: u32,
    /// Hard output ceiling; the runner must pass it to the provider.
    pub max_tokens: u32,
    pub prompt: String,
}

impl CanaryProbe {
    /// Build a deterministic probe for `key` and its `attempt` number.
    #[must_use]
    pub fn new(provider: &str, model: &str, key: &str, attempt: u64) -> Self {
        let digest = blake3::hash(format!("{key}#{attempt}").as_bytes());
        let bytes = digest.as_bytes();
        let nonce: String = hex::encode(bytes).chars().take(NONCE_HEX_LEN).collect();
        let a = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % OPERAND_MODULUS;
        let b = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) % OPERAND_MODULUS;
        let prompt = format!(
            "Reply with only this JSON object and nothing else: \
             {{\"tool\":\"{CANARY_TOOL_NAME}\",\"args\":{{\"nonce\":\"{nonce}\",\"sum\":<{a}+{b}>}}}} \
             where <{a}+{b}> is the integer result."
        );
        Self {
            provider: provider.to_owned(),
            model: model.to_owned(),
            nonce,
            a,
            b,
            max_tokens: MAX_CANARY_TOKENS,
            prompt,
        }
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

/// Executes one micro-canary against a provider. Implementations must honor
/// `probe.max_tokens` and must never fabricate a response.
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
    if resp.tokens_used > probe.max_tokens.min(MAX_CANARY_TOKENS) {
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

/// Per-model canary budget and audit trail.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanaryLedger {
    pub day_bucket: i64,
    pub count_today: u32,
    pub attempts_total: u64,
    pub last_attempt_ms: Option<i64>,
    pub tokens_spent: u64,
    pub passes: u32,
    pub failures: u32,
    pub last_result: Option<CanaryResult>,
    pub last_fail_code: Option<String>,
}

/// Why a canary was not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanarySkip {
    Disabled,
    Healthy,
    Cooldown,
    DailyCap,
}

/// Cooldown actually enforced: the configured value, never below the floor.
#[must_use]
pub fn effective_cooldown_ms(cfg: &DriftConfig) -> i64 {
    let secs = cfg.canary_cooldown_secs.max(MIN_CANARY_COOLDOWN_SECS);
    i64::try_from(secs)
        .unwrap_or(i64::MAX)
        .saturating_mul(MS_PER_SEC)
}

impl CanaryLedger {
    fn roll_day(&mut self, now_ms: i64) {
        let bucket = now_ms.div_euclid(MS_PER_DAY);
        if bucket != self.day_bucket {
            self.day_bucket = bucket;
            self.count_today = 0;
        }
    }

    /// Check cooldown and the daily cap, both clamped to the hard limits.
    pub fn gate(&mut self, cfg: &DriftConfig, now_ms: i64) -> Result<(), CanarySkip> {
        self.roll_day(now_ms);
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
        self.roll_day(now_ms);
        self.count_today = self.count_today.saturating_add(1);
        self.attempts_total = self.attempts_total.saturating_add(1);
        self.last_attempt_ms = Some(now_ms);
        self.attempts_total
    }

    /// Record the result. An unconfigured runner spent nothing, so its slot
    /// is returned to the daily budget (the cooldown still applies).
    pub fn settle(&mut self, result: CanaryResult, tokens: u32, fail_code: Option<&str>) {
        self.tokens_spent = self.tokens_spent.saturating_add(u64::from(tokens));
        self.last_result = Some(result);
        self.last_fail_code = fail_code.map(str::to_owned);
        match result {
            CanaryResult::Pass => self.passes = self.passes.saturating_add(1),
            CanaryResult::Fail => self.failures = self.failures.saturating_add(1),
            CanaryResult::Unconfigured => self.count_today = self.count_today.saturating_sub(1),
            CanaryResult::Unavailable => {}
        }
    }
}
