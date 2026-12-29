//! Orbis v1 wire payloads. Snapshot contents are sanitized, extensible daemon data.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub mod approvals;
pub use approvals::*;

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estop: Option<EstopSummary>,
}

/// Status intentionally omits the operator metadata returned by /v1/estop.
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct EstopSummary {
    pub active: bool,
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
    /// Whether this build can ask a person on the host computer to confirm the owner.
    /// When false, turn on login from a terminal.
    #[serde(default)]
    pub owner_confirmation_available: bool,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthInitRequest {
    pub username: String,
    pub password: String,
    /// 32 hex digits shown by the setup dialog on the host computer. Works once, for 120 seconds.
    #[schemars(extend("writeOnly" = true))]
    pub confirmation_code: String,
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
    /// Fingerprint the operator reviewed. When sent it must equal the stored one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_sha256: Option<String>,
    /// Answer text for a clarification or plan-decision request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
}

/// What a durable runtime request waits for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeRequestKind {
    #[default]
    Approval,
    Clarification,
    PlanDecision,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<RuntimeRequestKind>,
    /// `waiting_for_input`, `decided`, `consumed`, `cancelled` or `expired`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// `POST /v1/runtime-requests`: a durable request a run waits on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeRequestInput {
    pub kind: RuntimeRequestKind,
    /// One of the approval categories, e.g. `policy_change`.
    pub category: String,
    /// `low`, `medium`, `high` or `critical`.
    pub risk: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    pub requested_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Lowercase hex SHA-256 of the action, target and permission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_sha256: Option<String>,
    /// Seconds until the request expires undecided or unconsumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
}

/// `POST /v1/runtime-requests/{id}/cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeRequestCancel {
    pub reason: String,
}

/// `POST /v1/runtime-requests/{id}/consume`: the executor's current action.
/// Every bound field stored on the request must match exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuntimeRequestConsume {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_sha256: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct RuntimeRequestResponse {
    pub schema_version: u8,
    pub ok: bool,
    pub request: PendingApproval,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ApprovalDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct RuntimeRequestsResponse {
    pub schema_version: u8,
    pub ok: bool,
    pub count: usize,
    pub requests: Vec<PendingApproval>,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_round_trips_optional_estop_summary() {
        let mut body = json!({"schema_version": 1, "environment": "dev", "status": null});
        for active in [None, Some(true), Some(false)] {
            if let Some(active) = active {
                body["estop"] = json!({"active": active});
            }
            let status: StatusResponse = serde_json::from_value(body.clone()).unwrap();
            assert_eq!(serde_json::to_value(status).unwrap(), body);
        }
        body["estop"] = json!({"active": "false"});
        assert!(serde_json::from_value::<StatusResponse>(body).is_err());
    }
}
