//! Orbis v1 wire payloads. Snapshot contents are sanitized, extensible daemon data.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct HealthResponse {
    pub schema_version: u8,
    pub ok: bool,
    pub service: String,
    pub version: String,
    pub environment: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ReadyResponse {
    pub schema_version: u8,
    pub ready: bool,
    pub ready_reason: String,
    pub snapshot_age_s: Option<f64>,
    pub max_snapshot_age_s: f64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct StatusResponse {
    pub schema_version: u8,
    pub environment: String,
    pub status: Option<StatusSnapshot>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct StatusSnapshot {
    pub snapshot_at: Option<String>,
    pub updated_at: Option<String>,
    pub weekly_pct: Option<f64>,
    pub session_pct: Option<f64>,
    pub level: Option<String>,
    pub pace_line: Option<String>,
    #[serde(flatten)]
    pub fields: BTreeMap<String, Value>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ProvidersResponse {
    pub schema_version: u8,
    pub providers: ProviderRegistry,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ProviderRegistry {
    pub claude: Option<Provider>,
    pub anthropic: Option<Provider>,
    pub openai: Option<Provider>,
    pub codex: Option<Provider>,
    pub gemini: Option<Provider>,
    pub antigravity: Option<Provider>,
    #[serde(flatten)]
    pub other: BTreeMap<String, Value>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct Provider {
    pub enabled: Option<bool>,
    pub display_name: Option<String>,
    pub auth_mode: Option<String>,
    #[serde(flatten)]
    pub other: BTreeMap<String, Value>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ProviderAuth {
    pub enabled: bool,
    pub auth_ready: bool,
    pub status: String,
    pub auth_method: Option<String>,
    pub authenticated: Option<bool>,
    pub installed: Option<bool>,
    pub endpoint: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ProviderAuthResponse {
    pub schema_version: u8,
    pub ok: bool,
    pub providers: BTreeMap<String, ProviderAuth>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct AuthStatus {
    pub enabled: bool,
    pub authenticated: bool,
    pub lockout_remaining_s: u64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthInitRequest {
    pub username: String,
    pub password: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct AuthInitResponse {
    pub enabled: bool,
    pub recovery_codes: Vec<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub stay_logged_in: bool,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct SessionResponse {
    pub authenticated: bool,
}

/// Terminal decision. `deny` is accepted as an alias of `reject`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approve,
    #[serde(alias = "deny")]
    Reject,
    Expire,
}

/// An operator's decision submission (`POST` body).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionInput {
    pub decision: ApprovalDecision,
    pub revision: String,
    #[serde(rename = "attemptId")]
    pub attempt_id: String,
    pub actor: String,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PendingApproval {
    pub id: String,
    pub revision: String,
    pub category: String,
    pub risk: String,
    pub title: String,
    pub summary: String,
    pub requested_by: String,
    pub requested_at: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ApprovalsResponse {
    pub schema_version: u8,
    pub ok: bool,
    pub count: usize,
    pub pending: Vec<PendingApproval>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct DecisionResponse {
    pub schema_version: u8,
    pub ok: bool,
    pub status: String,
    pub decision: ApprovalDecision,
    #[serde(rename = "attemptId")]
    pub attempt_id: String,
    pub revision: String,
    pub id: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ErrorDetail {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct ErrorEnvelope {
    pub schema_version: u8,
    pub error: ErrorDetail,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
}
