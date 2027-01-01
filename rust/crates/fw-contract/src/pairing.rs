//! Browser pairing, owner device keys and computer readiness payloads.
//! A paired browser origin holds its own token. Responses never echo a stored token.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const PAIRING_BEGIN: &str = "/v1/pairing/begin";
pub const PAIRING_APPROVE: &str = "/v1/pairing/approve";
pub const PAIRING_DISCONNECT: &str = "/v1/pairing/disconnect";
pub const PAIRING_SESSIONS: &str = "/v1/pairing/sessions";
pub const PAIRING_DEVICE: &str = "/v1/pairing/device";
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
    /// A browser `session_id` or a `device_id`. Omit to disconnect the token that sent the
    /// request.
    pub session_id: Option<String>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairingDeviceRequest {
    /// Random ID the device keeps, 8 to 64 characters from `A-Z a-z 0-9 -`. Asking again
    /// with the same ID replaces that device's earlier key.
    pub client_id: String,
    /// Shown in the owner's list of connections. At most 64 characters.
    pub name: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PairingDeviceIssued {
    /// Shown once. The daemon keeps only its SHA-256 digest.
    pub token: String,
    pub device: PairingDevice,
}

/// One owner device whose key survives daemon restarts and updates.
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PairingDevice {
    pub device_id: String,
    pub name: String,
    /// Unix seconds.
    pub created_at: u64,
    /// Unix seconds, written at most once a day.
    pub last_used_at: u64,
    /// Unix seconds. Use moves it forward unless `fixed_expiry` is set.
    pub expires_at: u64,
    /// The bearer taken over from before the update. It ends at `expires_at` even when used.
    #[serde(default)]
    pub fixed_expiry: bool,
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
    /// Owner devices with their own key. Empty for a paired browser; a device sees only itself.
    #[serde(default)]
    pub devices: Vec<PairingDevice>,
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
pub struct DoctorAuditChain {
    /// Emergency stop log: `verified`, `legacy_prefix`, `absent`, `invalid` or `unknown`.
    pub estop: String,
    /// Operator outcome log, with the same values.
    pub operator: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct DoctorResponse {
    pub schema_version: u8,
    pub os: String,
    pub daemon: DoctorDaemon,
    pub provider_clis: Vec<DoctorCli>,
    pub memory: DoctorResource,
    pub disk: DoctorResource,
    /// SHA-256 chain check of the local audit logs. See `docs/ERROR_CODES.md`.
    pub audit_chain: DoctorAuditChain,
}
