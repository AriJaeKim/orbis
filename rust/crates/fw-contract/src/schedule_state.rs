//! Monitor command and notepad wire types of stored schedules.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const NOTEPAD: &str = "/v1/schedules/{id}/notepad";

/// Command checked before each cadence run. Runs without a shell, like a hook timer.
/// A run is dispatched only when its exact stdout differs from the last dispatched run.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleMonitor {
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    /// Milliseconds. Defaults to 30000; at most 120000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct NotepadEntry {
    pub key: String,
    pub value: String,
    pub updated_at_ms: i64,
}

/// Every entry of one schedule, ordered by key, with the limits writes must meet.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct ScheduleNotepad {
    pub schedule_id: String,
    pub entries: Vec<NotepadEntry>,
    /// UTF-8 bytes of every key and value.
    pub total_bytes: usize,
    pub max_key_chars: usize,
    pub max_value_bytes: usize,
    pub max_total_bytes: usize,
}

/// Insert or replace one note.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetScheduleNote {
    pub key: String,
    pub value: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
pub struct ScheduleNotepadResponse {
    pub schema_version: u8,
    pub notepad: ScheduleNotepad,
}
