//! Shared wire and persistence types for per-thread settings.
#![forbid(unsafe_code)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const PROFILE: &str = "/v1/threads/{id}/profile";
pub const HEALTH: &str = "/v1/threads/{id}/health";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutoClearTrigger {
    AfterTaskHandoff,
    #[serde(rename = "at_95_full")]
    At95PctFull,
    AfterIdleMinutes(u32),
    ManualOnly,
}

macro_rules! apply_fields {
    ($record:ident, $patch:ident, $($field:ident),+ $(,)?) => {
        $(if let Some(value) = $patch.$field {
            $record.$field = value;
        })+
    };
}

// A missing patch member preserves its value. An explicit null clears it.
// Keep persisted sparse fields and their three-state patch counterparts in sync.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_threshold_pct: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_threshold_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_rearm_pct: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_clear_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_clear_trigger: Option<AutoClearTrigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_clear_threshold_pct: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_clear_threshold_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_bookmark_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_restore_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_bookmark_md_path: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverridePatch {
    #[serde(default, deserialize_with = "crate::present")]
    pub auto_compact_enabled: Option<Option<bool>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub auto_compact_threshold_pct: Option<Option<u8>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub auto_compact_threshold_tokens: Option<Option<u64>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub compact_rearm_pct: Option<Option<u8>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub auto_clear_enabled: Option<Option<bool>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub auto_clear_trigger: Option<Option<AutoClearTrigger>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub auto_clear_threshold_pct: Option<Option<u8>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub auto_clear_threshold_tokens: Option<Option<u64>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub auto_bookmark_enabled: Option<Option<bool>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub auto_restore_enabled: Option<Option<bool>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub custom_bookmark_md_path: Option<Option<String>>,
}

impl ThreadOverrides {
    pub fn apply(&mut self, patch: OverridePatch) {
        apply_fields!(
            self,
            patch,
            auto_compact_enabled,
            auto_compact_threshold_pct,
            auto_compact_threshold_tokens,
            compact_rearm_pct,
            auto_clear_enabled,
            auto_clear_trigger,
            auto_clear_threshold_pct,
            auto_clear_threshold_tokens,
            auto_bookmark_enabled,
            auto_restore_enabled,
            custom_bookmark_md_path
        );
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadBindings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_panel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ml_claude_excluded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failover_opt_in: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BindingPatch {
    #[serde(default, deserialize_with = "crate::present")]
    pub project_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub workspace_root: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub worktree_path: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub branch: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub role: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub review_panel: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub mcp_profile: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub skills_profile: Option<Option<String>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub ml_claude_excluded: Option<Option<bool>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub failover_opt_in: Option<Option<bool>>,
}

impl ThreadBindings {
    pub fn apply(&mut self, patch: BindingPatch) {
        apply_fields!(
            self,
            patch,
            project_id,
            workspace_root,
            worktree_path,
            branch,
            role,
            review_panel,
            mcp_profile,
            skills_profile,
            ml_claude_excluded,
            failover_opt_in
        );
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("minProperties" = 1))]
pub struct ThreadProfilePatch {
    #[serde(default, deserialize_with = "crate::present")]
    pub overrides: Option<Option<OverridePatch>>,
    #[serde(default, deserialize_with = "crate::present")]
    pub bindings: Option<Option<BindingPatch>>,
}

#[derive(Debug, Default, Clone, Copy, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TokenSource {
    Reported,
    Estimated,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadRuntime<T = String> {
    pub hysteresis_armed: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub prior_compactions: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generation: u64,
    pub last_compact: Option<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compact_snapshot: Option<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compact_snapshot_sha: Option<String>,
    pub last_bookmark: Option<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_bookmark_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_bookmark_warning: Option<String>,
    pub last_clear: Option<T>,
    pub last_restore: Option<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_restore_sha: Option<String>,
    pub last_clear_blocked_reason: Option<String>,
    pub restored_bookmark_sha: Option<String>,
    pub observed_tokens: Option<u64>,
    pub observed_context_pct: Option<u8>,
    pub token_source: TokenSource,
}

#[test]
fn default_runtime_omits_bookmark_extensions_for_legacy_readers() {
    let value = serde_json::to_value(ThreadRuntime::<String>::default()).unwrap();
    for key in [
        "prior_compactions",
        "generation",
        "last_compact_snapshot",
        "last_compact_snapshot_sha",
        "last_bookmark_sha",
        "last_restore_sha",
        "last_bookmark_warning",
    ] {
        assert!(value.get(key).is_none());
    }
    assert_eq!(serde_json::from_value::<ThreadRuntime>(value).unwrap(), ThreadRuntime::default());
}

fn is_zero<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl<T> Default for ThreadRuntime<T> {
    fn default() -> Self {
        Self {
            hysteresis_armed: true,
            prior_compactions: 0,
            generation: 0,
            last_compact: None,
            last_compact_snapshot: None,
            last_compact_snapshot_sha: None,
            last_bookmark: None,
            last_bookmark_sha: None,
            last_bookmark_warning: None,
            last_clear: None,
            last_restore: None,
            last_restore_sha: None,
            last_clear_blocked_reason: None,
            restored_bookmark_sha: None,
            observed_tokens: None,
            observed_context_pct: None,
            token_source: TokenSource::Unknown,
        }
    }
}

#[derive(JsonSchema)]
pub struct ThreadProfileResponse {
    pub schema_version: u32,
    pub revision: u64,
    pub thread_key: String,
    pub updated_at: Option<String>,
    pub overrides: ThreadOverrides,
    pub bindings: ThreadBindings,
    pub effective_policy: std::collections::BTreeMap<String, serde_json::Value>,
    pub overridden_fields: Vec<String>,
    pub runtime: ThreadRuntime,
}

#[derive(JsonSchema)]
pub struct ThreadHealthResponse {
    pub schema_version: u32,
    pub revision: u64,
    pub thread_key: String,
    pub effective_policy: std::collections::BTreeMap<String, serde_json::Value>,
    pub runtime: ThreadRuntime,
    pub warnings: Vec<String>,
}
