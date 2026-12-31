//! Managed settings only. Provider files and paths never cross the API.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EfficiencyProvider {
    Claude,
    Codex,
    Gemini,
}

#[derive(Default, Clone, Copy, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EfficiencyEffort {
    Low,
    #[default]
    Medium,
    High,
    Xhigh,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EfficiencyClaude {
    pub enable_tool_search: bool,
    #[schemars(range(min = 1000, max = 100000))]
    pub max_mcp_output_tokens: u32,
    #[schemars(range(min = 50000, max = 500000))]
    pub auto_compact_window: u32,
}

impl Default for EfficiencyClaude {
    fn default() -> Self {
        Self {
            enable_tool_search: true,
            max_mcp_output_tokens: 12_000,
            auto_compact_window: 175_000,
        }
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EfficiencyCodex {
    #[schemars(range(min = 50000, max = 500000))]
    pub model_auto_compact_token_limit: u32,
    #[schemars(range(min = 1000, max = 100000))]
    pub tool_output_token_limit: u32,
    pub model_reasoning_effort: EfficiencyEffort,
}

impl Default for EfficiencyCodex {
    fn default() -> Self {
        Self {
            model_auto_compact_token_limit: 160_000,
            tool_output_token_limit: 10_000,
            model_reasoning_effort: EfficiencyEffort::Medium,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EfficiencyApply {
    #[schemars(length(min = 1, max = 3), extend("uniqueItems" = true))]
    pub providers: Vec<EfficiencyProvider>,
    pub dry_run: bool,
    #[serde(default)]
    pub claude: EfficiencyClaude,
    #[serde(default)]
    pub codex: EfficiencyCodex,
}

impl EfficiencyApply {
    pub fn valid(&self) -> bool {
        let window = 50_000..=500_000;
        let output = 1_000..=100_000;
        (1..=3).contains(&self.providers.len())
            && self
                .providers
                .iter()
                .enumerate()
                .all(|(i, p)| !self.providers[..i].contains(p))
            && window.contains(&self.claude.auto_compact_window)
            && window.contains(&self.codex.model_auto_compact_token_limit)
            && output.contains(&self.claude.max_mcp_output_tokens)
            && output.contains(&self.codex.tool_output_token_limit)
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EfficiencyRollback {
    pub provider: EfficiencyProvider,
    pub backup_id: Option<String>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EfficiencyDrift {
    Aligned,
    Drifted,
    MissingFile,
}

pub type Fields = BTreeMap<String, Value>;

#[derive(Serialize, JsonSchema)]
pub struct EfficiencyInspection {
    pub provider: EfficiencyProvider,
    pub current: Fields,
    pub recommended: Fields,
    pub drift: EfficiencyDrift,
    pub backups: Vec<String>,
    pub error: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct EfficiencyStatus {
    pub providers: Vec<EfficiencyInspection>,
    pub rtk_available: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct EfficiencyDiff {
    pub field: String,
    pub before: Value,
    pub after: Value,
}

#[derive(Serialize, JsonSchema)]
pub struct EfficiencyChange {
    pub provider: EfficiencyProvider,
    pub diff: Vec<EfficiencyDiff>,
    pub backup_id: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct EfficiencyReport {
    pub dry_run: bool,
    pub changes: Vec<EfficiencyChange>,
}

#[derive(Serialize, JsonSchema)]
pub struct EfficiencyRestored {
    pub provider: EfficiencyProvider,
    pub backup_id: String,
    pub pre_rollback_backup_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_presets_preserve_40k_clear_compact_headroom() {
        const MIN_HEADROOM: u32 = 40_000;
        const CLAUDE_DEFAULT_CLEAR: u32 = 120_000;
        const CODEX_DEFAULT_CLEAR: u32 = 100_000;

        let claude = EfficiencyClaude::default();
        assert_eq!(claude.auto_compact_window, 175_000);
        assert!(
            CLAUDE_DEFAULT_CLEAR + MIN_HEADROOM <= claude.auto_compact_window,
            "Claude preset must satisfy 40K clear/compact headroom"
        );

        let codex = EfficiencyCodex::default();
        assert_eq!(codex.model_auto_compact_token_limit, 160_000);
        assert!(
            CODEX_DEFAULT_CLEAR + MIN_HEADROOM <= codex.model_auto_compact_token_limit,
            "Codex preset must satisfy 40K clear/compact headroom"
        );
    }
}
