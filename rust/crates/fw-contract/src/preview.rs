//! Wire schemas for headless DOM snapshot and public URL fetch operations.
#![forbid(unsafe_code)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const PREVIEW_SNAPSHOT: &str = "/v1/preview/snapshot";
pub const PREVIEW_FETCH: &str = "/v1/preview/fetch";

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PreviewViewport {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewSnapshotRequest {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub max_chars: Option<usize>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PreviewSnapshotResponse {
    pub ok: bool,
    pub schema_version: u8,
    pub url: String,
    pub final_url: String,
    pub title: Option<String>,
    pub text: String,
    pub truncated: bool,
    pub viewport: PreviewViewport,
    pub untrusted_external_content: bool,
    pub content_notice: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewFetchRequest {
    pub url: String,
    #[serde(default)]
    pub max_chars: Option<usize>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PreviewFetchResponse {
    pub ok: bool,
    pub schema_version: u8,
    pub url: String,
    pub final_url: String,
    pub status: u16,
    pub content_type: Option<String>,
    pub title: Option<String>,
    pub text: String,
    pub truncated: bool,
    pub untrusted_external_content: bool,
    pub content_notice: String,
}

pub const PREVIEW_HTML_PREPARE: &str = "/v1/preview/html/prepare";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
pub enum PreviewHtmlPrepareRequest {
    Inline { html: String },
    Workspace { path: String },
}

/// Render only in a sandboxed iframe without allow-same-origin.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PreviewHtmlPrepareResponse {
    pub ok: bool,
    pub schema_version: u8,
    pub srcdoc: String,
    pub size_bytes: usize,
}
