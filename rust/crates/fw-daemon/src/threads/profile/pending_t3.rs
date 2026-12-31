use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// A dropped run or lost receipt must not hold a thread forever.
const PENDING_T3_EXPIRY_SECS: i64 = 15 * 60;

/// A T3 submission whose start is not yet proven. A clean reset can lose its
/// receipt or keep earlier uncertainty after a queued retry is cancelled.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingT3Context {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub bookmark_sha256: Option<String>,
    /// Rebuild a queued handoff only after startup, checking its original digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_summary: Option<String>,
    // Bind the pending change to the bookmark it may replace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_bookmark_sha256: Option<String>,
    /// Newest message before the first unresolved context reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lost_after: Option<String>,
    /// A partial projection of retries cannot prove that none started.
    #[serde(default)]
    pub reset_attempts: usize,
    #[serde(default)]
    pub recorded_at: DateTime<Utc>,
}

impl PendingT3Context {
    pub(crate) fn next_reset(previous: Option<&Self>, source: &str) -> (String, usize) {
        let earliest = previous
            .and_then(|p| p.lost_after.as_deref())
            .unwrap_or(source);
        let attempts = previous.map_or(1, |p| p.attempts().saturating_add(1));
        (earliest.to_owned(), attempts)
    }

    pub(crate) fn attempts(&self) -> usize {
        // Legacy queued records only carried an anchor on a retry.
        if self.reset_attempts == 0 && self.run_id.is_some() && self.lost_after.is_some() {
            return 2;
        }
        self.reset_attempts.max(1)
    }

    /// A clock that moved backwards also expires, so it cannot extend the hold.
    pub(crate) fn expired(&self, now: DateTime<Utc>) -> bool {
        !(0..PENDING_T3_EXPIRY_SECS)
            .contains(&now.signed_duration_since(self.recorded_at).num_seconds())
    }
}
