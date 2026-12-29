use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A dropped run or lost receipt must not hold a thread forever.
const PENDING_T3_EXPIRY_SECS: i64 = 15 * 60;

/// A T3 submission whose start is not yet proven. Without `run_id`, no receipt
/// arrived for the clean reset sent after `lost_after`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingT3Context {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub bookmark_sha256: Option<String>,
    // A clean turn stages no snapshot. Bind it to the bookmark it may replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_bookmark_sha256: Option<String>,
    /// Newest message before a clean reset with no receipt. A later queued
    /// retry keeps it, because the earlier turn may still have started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost_after: Option<String>,
    #[serde(default)]
    pub recorded_at: DateTime<Utc>,
}

impl PendingT3Context {
    /// A clock that moved backwards also expires, so it cannot extend the hold.
    pub(crate) fn expired(&self, now: DateTime<Utc>) -> bool {
        !(0..PENDING_T3_EXPIRY_SECS)
            .contains(&now.signed_duration_since(self.recorded_at).num_seconds())
    }
}
