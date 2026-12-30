//! Local media metadata. Missing measurements are explicit JSON nulls.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const MEDIA_PROBE: &str = "/v1/media/probe";

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct MediaProbeResponse {
    pub ok: bool,
    pub schema_version: u8,
    pub mime: String,
    pub size_bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
    pub pages: Option<u32>,
}
