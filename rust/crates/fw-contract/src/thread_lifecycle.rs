//! Read-only recommendations. Latches and compaction counts are daemon-owned.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const EVALUATE: &str = "/v1/threads/{id}/lifecycle/evaluate";

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadLifecycleObservation {
    pub provider: String,
    pub model: String,
    pub context_window: u64,
    pub current_tokens: u64,
    #[serde(default = "standard")]
    pub task_profile: String,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default = "unknown")]
    pub cache_state: String,
    pub cache_ttl_seconds: Option<u32>,
    #[serde(default = "growth")]
    pub avg_turn_growth_tokens: u64,
    #[serde(default = "limit")]
    pub max_compactions_before_clear: u32,
    #[serde(default = "horizon")]
    pub horizon_turns: u32,
    #[serde(default = "prefix")]
    pub prefix_tokens: u64,
    #[serde(default = "summary")]
    pub summary_tokens: u64,
    #[serde(default = "bookmark")]
    pub bookmark_tokens: u64,
    #[serde(default)]
    pub tool_output_bloat_ratio: f64,
    #[serde(default)]
    pub stale_turn_ratio: f64,
    #[serde(default = "unavailable")]
    pub bookmark_unavailable: bool,
    #[serde(default)]
    pub active_uncommitted_edit: bool,
    #[serde(default)]
    pub mid_tool_chain: bool,
    #[serde(default)]
    pub active_multi_file_diff: bool,
    #[serde(default)]
    pub live_subagent_wait: bool,
    #[serde(default)]
    pub task_handoff_complete: bool,
    #[serde(default)]
    pub compact_mutates_prefix: bool,
}

fn standard() -> String {
    "standard".into()
}
fn unknown() -> String {
    "unknown".into()
}
fn unavailable() -> bool {
    true
}
fn growth() -> u64 {
    4000
}
fn limit() -> u32 {
    2
}
fn horizon() -> u32 {
    6
}
fn prefix() -> u64 {
    8000
}
fn summary() -> u64 {
    2000
}
fn bookmark() -> u64 {
    3000
}

impl ThreadLifecycleObservation {
    pub fn new(provider: String, model: String, context_window: u64, current_tokens: u64) -> Self {
        Self {
            provider,
            model,
            context_window,
            current_tokens,
            task_profile: standard(),
            effort: None,
            cache_state: unknown(),
            cache_ttl_seconds: None,
            avg_turn_growth_tokens: growth(),
            max_compactions_before_clear: limit(),
            horizon_turns: horizon(),
            prefix_tokens: prefix(),
            summary_tokens: summary(),
            bookmark_tokens: bookmark(),
            tool_output_bloat_ratio: 0.,
            stale_turn_ratio: 0.,
            bookmark_unavailable: true,
            active_uncommitted_edit: false,
            mid_tool_chain: false,
            active_multi_file_diff: false,
            live_subagent_wait: false,
            task_handoff_complete: false,
            compact_mutates_prefix: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadLifecycleDecision {
    Compact,
    ClearBookmarkRestore,
    Defer,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ThreadLifecycleEvaluation {
    pub trigger_hit: bool,
    pub ideal_trigger_tokens: u64,
    pub hard_clear_tokens: u64,
    pub rearm_tokens: u64,
    pub decision: ThreadLifecycleDecision,
    pub reason_codes: Vec<String>,
    pub require_bookmark_verified: bool,
    pub next_armed: bool,
    pub cost_comparison: ThreadLifecycleCosts,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ThreadLifecycleCosts {
    pub compact_effective_tokens: u64,
    pub clear_restore_effective_tokens: u64,
    pub estimated_savings_tokens: u64,
    pub estimated_savings_pct: f64,
    pub cache_impact: ThreadLifecycleCacheImpact,
    pub drift_score: f64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ThreadLifecycleCacheImpact {
    pub read_multiplier: f64,
    pub write_multiplier: f64,
    pub prefix_bust_tokens: u64,
    pub cold_rebuild_tokens: u64,
}
