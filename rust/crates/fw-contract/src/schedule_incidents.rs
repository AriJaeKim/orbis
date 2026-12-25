//! Wire types of the schedule incident log.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const INCIDENTS: &str = "/v1/schedules/incidents";
pub const INCIDENT: &str = "/v1/schedules/incidents/{id}";

/// What kind of failure an incident tracks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleIncidentKind {
    /// A run failed.
    Failure,
    /// A run ran out of time.
    Timeout,
    /// The monitor command failed on consecutive runs.
    MonitorFailure,
    /// Runs keep failing the same way, so the schedule needs a new plan.
    Stalled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleIncidentStatus {
    Open,
    Acknowledged,
    Resolved,
}

/// How an incident ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleIncidentResolution {
    /// A later run, or monitor check, succeeded.
    Recovered,
    /// Someone resolved it.
    Manual,
}

/// One stretch of failures of one schedule. Holds no prompt, output or error text.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct ScheduleIncident {
    pub id: i64,
    pub schedule_id: String,
    pub schedule_name: String,
    pub kind: ScheduleIncidentKind,
    pub status: ScheduleIncidentStatus,
    /// Machine code of the failure, when it had one.
    pub reason: Option<String>,
    /// Latest failed run.
    pub occurrence_id: String,
    pub run_number: u64,
    /// Failed runs since the incident opened, including the one that opened it.
    pub failure_count: u64,
    pub opened_at_ms: i64,
    pub last_failure_at_ms: i64,
    pub acknowledged_at_ms: Option<i64>,
    pub resolved_at_ms: Option<i64>,
    pub resolution: Option<ScheduleIncidentResolution>,
}

/// Every unresolved incident, then the most recently resolved ones.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
pub struct ScheduleIncidentsResponse {
    pub schema_version: u8,
    /// Open and acknowledged incidents.
    pub unresolved_count: usize,
    pub incidents: Vec<ScheduleIncident>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleIncidentUpdate {
    Acknowledged,
    Resolved,
}

/// Acknowledge or resolve one incident. A resolved incident stays as it is.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateScheduleIncident {
    pub status: ScheduleIncidentUpdate,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
pub struct ScheduleIncidentResponse {
    pub schema_version: u8,
    pub incident: ScheduleIncident,
}
