//! Local media metadata and sandboxed HTML preview envelopes.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Workspace text previews are capped at 128 KiB. Binary files return empty content.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceFileResponse {
    pub schema_version: u8,
    #[schemars(extend("const" = true))]
    pub ok: bool,
    pub root: String,
    pub path: String,
    pub size: u64,
    pub size_bytes: u64,
    pub binary: bool,
    #[schemars(required, extend("type" = ["string", "null"]))]
    pub mime: Option<String>,
    pub truncated: bool,
    pub content: String,
}

pub const ROUTE_MEDIA_PROBE: &str = "/v1/media/probe";
pub const ROUTE_PREVIEW_HTML_PREPARE: &str = "/v1/preview/html/prepare";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    Svg,
    Video,
    Audio,
    Pdf,
    Html,
    Document,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MediaProbeResponse {
    pub ok: bool,
    pub schema_version: u8,
    pub kind: MediaKind,
    pub mime: String,
    pub bytes: u64,
    pub filename: String,
    pub range_supported: bool,
    pub previewable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HtmlPreviewPrepareRequest {
    #[serde(default)]
    pub html: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HtmlPreviewPrepareResponse {
    pub ok: bool,
    pub schema_version: u8,
    pub title: String,
    pub byte_len: u64,
    pub srcdoc: String,
    pub source: String,
    pub csp: String,
    pub sandbox: String,
    #[serde(default)]
    pub warnings: Vec<String>,
}
