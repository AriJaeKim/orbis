//! Wire types for the persisted tool-call and subagent trace history.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// One list row. It never carries the tool output. A value nobody measured is
/// `null`, and an unnamed tool, thread or host reads `"unknown"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSummaryRow {
    pub id: i64,
    pub thread_id: String,
    pub run_id: String,
    pub tool_name: String,
    pub state: String,
    pub duration_ms: Option<u64>,
    /// Size of the stored (redacted) output. `null` when none was recorded.
    pub output_bytes: Option<u64>,
    pub host: String,
    /// Unix milliseconds.
    pub started_at: Option<i64>,
    /// Unix milliseconds.
    pub finished_at: Option<i64>,
}

/// A summary plus one slice of its output. `offset` and `limit` count bytes and
/// `output_chunk` always starts and ends on a character boundary, so the next
/// page starts at `offset + output_chunk.len()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceDetailPage {
    #[serde(flatten)]
    pub summary: TraceSummaryRow,
    pub output_chunk: String,
    pub offset: u64,
    pub limit: u64,
    pub total_bytes: Option<u64>,
    pub has_more: bool,
}

/// Bounds on the on-disk history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceRetentionPolicy {
    pub enabled: bool,
    pub retention_days: u32,
    /// Limit on stored row bytes, including a fixed per-row allowance.
    pub max_bytes: u64,
}

impl Default for TraceRetentionPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            retention_days: 7,
            max_bytes: 64 * 1024 * 1024,
        }
    }
}
