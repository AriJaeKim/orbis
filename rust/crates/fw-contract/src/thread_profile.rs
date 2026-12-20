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

// A missing patch member preserves its value. An explicit null clears it.
// Keep persisted sparse fields and their three-state patch counterparts in sync.
macro_rules! sparse {
    ($record:ident, $patch:ident, { $($field:ident: $ty:ty),+ $(,)? }) => {
        #[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $record {
            $(#[serde(skip_serializing_if = "Option::is_none")]
            pub $field: Option<$ty>,)+
        }

        #[derive(Debug, Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub struct $patch {
            $(#[serde(default, deserialize_with = "crate::present")]
            pub $field: Option<Option<$ty>>,)+
        }

        impl $record {
            pub fn apply(&mut self, patch: $patch) {
                $(if let Some(value) = patch.$field {
                    self.$field = value;
                })+
            }
        }
    };
}

sparse!(ThreadOverrides, OverridePatch, {
    auto_compact_enabled: bool,
    auto_compact_threshold_pct: u8,
    auto_compact_threshold_tokens: u64,
    compact_rearm_pct: u8,
    auto_clear_enabled: bool,
    auto_clear_trigger: AutoClearTrigger,
    auto_clear_threshold_pct: u8,
    auto_clear_threshold_tokens: u64,
    auto_bookmark_enabled: bool,
    auto_restore_enabled: bool,
    custom_bookmark_md_path: String,
});

sparse!(ThreadBindings, BindingPatch, {
    project_id: String,
    workspace_root: String,
    worktree_path: String,
    branch: String,
    role: String,
    review_panel: String,
    mcp_profile: String,
    skills_profile: String,
    ml_claude_excluded: bool,
    failover_opt_in: bool,
});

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
    pub last_compact: Option<T>,
    pub last_bookmark: Option<T>,
    pub last_clear: Option<T>,
    pub last_restore: Option<T>,
    pub last_clear_blocked_reason: Option<String>,
    pub restored_bookmark_sha: Option<String>,
    pub observed_tokens: Option<u64>,
    pub observed_context_pct: Option<u8>,
    pub token_source: TokenSource,
}

impl<T> Default for ThreadRuntime<T> {
    fn default() -> Self {
        Self {
            hysteresis_armed: true,
            last_compact: None,
            last_bookmark: None,
            last_clear: None,
            last_restore: None,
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
