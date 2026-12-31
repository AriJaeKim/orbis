//! Shared wire and persistence types for fail-closed dual thread bookmarks and restores.
#![forbid(unsafe_code)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const BOOKMARK: &str = "/v1/threads/{id}/bookmark";
pub const RESTORE: &str = "/v1/threads/{id}/restore";
pub const BOOKMARK_SCHEMA_VERSION: u32 = 2;
pub const MANAGED_SECTION_START: &str = "<!-- orbis:bookmark:start -->";
pub const MANAGED_SECTION_END: &str = "<!-- orbis:bookmark:end -->";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BookmarkSource {
    Manual,
    AutoCompact,
    AutoClear,
    PreFailover,
    ExternalHook,
}

impl BookmarkSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AutoCompact => "auto_compact",
            Self::AutoClear => "auto_clear",
            Self::PreFailover => "pre_failover",
            Self::ExternalHook => "external_hook",
        }
    }
}

/// Authoritative secret-redacted bookmark record persisted in `sessions/bookmarks/<key>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadBookmark {
    pub schema_version: u32,
    pub thread_key: String,
    pub generation: u64,
    pub revision: u64,
    pub saved_at: String,
    pub source: BookmarkSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_goals: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_tasks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_decisions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
    pub content_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BookmarkPaths {
    pub json_path: String,
    pub markdown_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_markdown_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BookmarkRestoreState {
    pub generation: u64,
    pub last_bookmark_sha: Option<String>,
    pub last_restore_sha: Option<String>,
    pub restored_bookmark_sha: Option<String>,
    pub last_bookmark: Option<String>,
    pub last_clear: Option<String>,
    pub last_restore: Option<String>,
    pub last_clear_blocked_reason: Option<String>,
    pub needs_restore: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BookmarkSaveSource {
    Manual,
    ExternalHook,
}

impl From<BookmarkSaveSource> for BookmarkSource {
    fn from(source: BookmarkSaveSource) -> Self {
        match source {
            BookmarkSaveSource::Manual => Self::Manual,
            BookmarkSaveSource::ExternalHook => Self::ExternalHook,
        }
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadBookmarkSaveRequest {
    #[serde(default)]
    pub source: Option<BookmarkSaveSource>,
    pub summary: String,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub active_goals: Vec<String>,
    #[serde(default)]
    pub pending_tasks: Vec<String>,
    #[serde(default)]
    pub open_files: Vec<String>,
    #[serde(default)]
    pub key_decisions: Vec<String>,
    #[serde(default)]
    pub next_step: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadBookmarkResponse {
    pub schema_version: u32,
    pub thread_key: String,
    pub bookmark: Option<ThreadBookmark>,
    pub content_sha256: Option<String>,
    pub markdown_sha256: Option<String>,
    pub markdown_path: Option<String>,
    pub markdown_preview: Option<String>,
    pub paths: Option<BookmarkPaths>,
    pub restore_state: BookmarkRestoreState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadBookmarkSaveResponse {
    pub schema_version: u32,
    pub thread_key: String,
    pub bookmark: ThreadBookmark,
    pub content_sha256: String,
    pub markdown_sha256: String,
    pub paths: BookmarkPaths,
    pub markdown_preview: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadBookmarkRestoreRequest {
    /// Optional SHA-256 precondition; returns 409 if the stored bookmark digest differs.
    #[serde(default)]
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BookmarkRestoreBundle {
    pub schema_version: u32,
    pub thread_key: String,
    pub generation: u64,
    pub content_sha256: String,
    pub markdown_sha256: String,
    pub bookmark: ThreadBookmark,
    pub paths: BookmarkPaths,
    pub restore_prompt: String,
    pub last_restore_sha: Option<String>,
    pub restored_at: Option<String>,
}
