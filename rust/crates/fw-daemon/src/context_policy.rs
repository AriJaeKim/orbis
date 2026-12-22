// Context compression inspired by NousResearch/hermes-agent and earendil-works/pi
// (MIT License). See NOTICE.
#![forbid(unsafe_code)]

/// Default `auto_compact_threshold_pct` percentage (backstop).
pub const DEFAULT_AUTO_COMPACT_THRESHOLD_PCT: u8 = 85;
/// Default `auto_clear_threshold_pct` percentage (clear precedes compact).
pub const DEFAULT_AUTO_CLEAR_THRESHOLD_PCT: u8 = 60;
/// Minimum required token headroom between clear and compact backstop (`clear + 40_000 <= compact`).
pub const MIN_CLEAR_COMPACT_HEADROOM_TOKENS: u64 = 40_000;
/// Default clear / compact backstop thresholds for Claude models (120K clear / 175K compact).
pub const CLAUDE_DEFAULT_CLEAR_TOKENS: u64 = 120_000;
pub const CLAUDE_DEFAULT_COMPACT_TOKENS: u64 = 175_000;
/// Default clear / compact backstop thresholds for Codex models (100K clear / 160K compact).
pub const CODEX_DEFAULT_CLEAR_TOKENS: u64 = 100_000;
pub const CODEX_DEFAULT_COMPACT_TOKENS: u64 = 160_000;
/// Default clear / compact backstop thresholds for Antigravity/Gemini models (150K clear / 190K compact).
pub const ANTIGRAVITY_DEFAULT_CLEAR_TOKENS: u64 = 150_000;
pub const ANTIGRAVITY_DEFAULT_COMPACT_TOKENS: u64 = 190_000;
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
pub const MIN_AUTO_CLEAR_THRESHOLD_PCT: u8 = 25;
/// Maximum allowed configurable `auto_clear_threshold_pct`.
pub const MAX_AUTO_CLEAR_THRESHOLD_PCT: u8 = 94;
/// Default warm-cache TTL in seconds (1-hour observed Claude KV prompt cache window).
pub const DEFAULT_WARM_CACHE_TTL_SECS: u64 = 3600;
/// Minimum allowed `warm_cache_compact_ttl_secs` (1 minute).
pub const MIN_WARM_CACHE_TTL_SECS: u64 = 60;
/// Maximum allowed `warm_cache_compact_ttl_secs` (1 hour).
pub const MAX_WARM_CACHE_TTL_SECS: u64 = 3600;
/// Default minimum thread token count before proactive warm-cache `/compact` triggers.
pub const DEFAULT_WARM_CACHE_MIN_TOKENS: u64 = 20_000;
/// Minimum allowed configurable `warm_cache_min_tokens`.
pub const MIN_WARM_CACHE_MIN_TOKENS: u64 = 1;

/// Most recent complete or in-progress turns retained verbatim.
pub const RECENT_PROTECTED_TURNS: usize = 4;
/// Age in turns at which even small tool results may be replaced, if a stub is shorter.
pub const STALE_TOOL_RESULT_AGE_TURNS: usize = 12;
/// Tool payload size in UTF-8 bytes eligible for replacement outside the protected turns.
pub const OVERSIZED_TOOL_RESULT_BYTES: usize = 4_096;
/// Stage 1 is sufficient below this fraction (numerator, denominator) of the trigger in tokens.
pub const STAGE1_SUFFICIENT_RATIO: (u128, u128) = (9, 10);
/// Maximum UTF-8 bytes in the deterministic summary, including headers and omission markers.
pub const MAX_FALLBACK_SUMMARY_BYTES: usize = 4_096;
/// Maximum number of background compaction provider rules.
pub const MAX_COMPACTION_MODEL_OVERRIDES: usize = 32;

const PERCENT_SCALE: u128 = 100;

mod actions;
mod compaction;
mod migration;
mod policy;
pub(crate) mod verifier;

pub use actions::*;
pub use compaction::*;
pub use migration::*;
pub use policy::*;

#[cfg(test)]
mod tests;
