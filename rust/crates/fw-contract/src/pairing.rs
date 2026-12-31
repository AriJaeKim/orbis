//! Browser pairing and computer readiness payloads.
//! A paired browser origin holds its own token. Responses never echo a stored token.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const PAIRING_BEGIN: &str = "/v1/pairing/begin";
pub const PAIRING_APPROVE: &str = "/v1/pairing/approve";
pub const PAIRING_DISCONNECT: &str = "/v1/pairing/disconnect";
pub const PAIRING_SESSIONS: &str = "/v1/pairing/sessions";
pub const DOCTOR: &str = "/v1/doctor";

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairingBeginRequest {
    /// Exact browser origin, for example `https://app.example.com`.
    pub origin: String,
    /// Ask for a connection that survives daemon restarts.
    #[serde(default)]
    pub remember: bool,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PairingGrant {
    pub grant_id: String,
    pub origin: String,
    pub remember: bool,
    /// Unix seconds.
    pub expires_at: u64,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairingApproveRequest {
    pub grant_id: String,
    /// Overrides the remember choice made at `begin`.
    pub remember: Option<bool>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PairingApproved {
    /// Shown once. The daemon keeps only its SHA-256 digest.
    pub token: String,
    pub session_id: String,
    pub origin: String,
    pub remembered: bool,
    /// Unix seconds. A remembered connection ends 30 days after approval.
    pub expires_at: Option<u64>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairingDisconnectRequest {
    /// Omit to disconnect the token that sent the request.
    pub session_id: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PairingDisconnected {
    pub disconnected: bool,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PairingSession {
    pub session_id: String,
    pub origin: String,
    pub remembered: bool,
    /// Unix seconds.
    pub created_at: u64,
    /// Unix seconds. A remembered connection ends 30 days after approval.
    pub expires_at: Option<u64>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PairingSessions {
    pub sessions: Vec<PairingSession>,
    /// Requests waiting for approval. Empty for a paired browser.
    pub pending: Vec<PairingGrant>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct DoctorCli {
    pub id: String,
    pub label: String,
    /// `found`, `missing` or `unknown`.
    pub status: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct DoctorResource {
    /// `ok`, `low` or `unknown`.
    pub status: String,
    /// `null` when the host could not report it. Never `0` for unknown.
    pub total_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub used_percent: Option<f64>,
    /// Pressure level: `ok`, `warning`, `critical` or `unknown`.
    pub level: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct DoctorDaemon {
    /// `connected` whenever the daemon answers.
    pub status: String,
    pub version: String,
    pub environment: String,
    /// `ready`, `not_ready` or `unknown`.
    pub snapshot: String,
    /// When this daemon process started; `null` when the host could not report it.
    pub started_at_ms: Option<u64>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct DoctorResponse {
    pub schema_version: u8,
    pub os: String,
    pub daemon: DoctorDaemon,
    pub provider_clis: Vec<DoctorCli>,
    pub memory: DoctorResource,
    pub disk: DoctorResource,
}
