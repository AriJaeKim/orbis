//! Read-only summary of recent gate/regression suite receipts under `<state_dir>/gates/receipts/`.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use serde::Serialize;
use serde_json::Value;

use crate::storage::{
    is_reparse_or_symlink, read as read_bounded_no_follow, verify_dir_no_reparse,
};
use fw_http_proto::{Response, SCHEMA_VERSION, json_response};

/// Primary API route for recent regression/gate receipt summaries.
pub const REGRESSION_SUMMARY_PATH: &str = "/v1/regression/summary";

/// Maximum number of newest receipts, valid or corrupt, summarized per request.
pub const MAX_REGRESSION_RECEIPTS: usize = 25;
/// Maximum number of files opened per request, so stray records cannot unbound the scan.
pub const MAX_REGRESSION_FILES_READ: usize = 4 * MAX_REGRESSION_RECEIPTS;
const BYTES_PER_KIB: usize = 1024;
/// Maximum size in bytes allowed for a single receipt file.
pub const MAX_RECEIPT_FILE_BYTES: usize = 512 * BYTES_PER_KIB;

const GATES_DIR: &str = "gates";
const RECEIPTS_DIR: &str = "receipts";
const RECEIPT_EXTENSION: &str = ".json";
const SIDECAR_SUFFIXES: [&str; 3] = [".gate.json", ".sidecar.json", ".meta.json"];
const HIDDEN_PREFIX: char = '.';
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";
const STATUS_PASSED: &str = "passed";
const STATUS_FAILED: &str = "failed";
const CANCELLED_STATUSES: [&str; 2] = ["cancelled", "canceled"];
/// Default gate queue `cancel_receipt_prefix`.
const CANCEL_RECORD_PREFIX: &str = "cancel-";
/// Fields only a gate queue cancellation record has.
const CANCEL_RECORD_FIELDS: [&str; 2] = ["slot_released", "terminated_at"];
/// Lane reported for receipts that do not name one.
const LANE_UNKNOWN: &str = "unknown";
const EPOCH_FALLBACK_MS: u64 = 0;
const ZERO_COUNT: usize = 0;
const HTTP_OK: u16 = 200;

/// Aggregated counts for inspected regression receipts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegressionCounts {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub skipped_corrupt: usize,
}

impl RegressionCounts {
    const fn empty() -> Self {
        Self {
            total: ZERO_COUNT,
            passed: ZERO_COUNT,
            failed: ZERO_COUNT,
            skipped_corrupt: ZERO_COUNT,
        }
    }
}

/// Pass and fail counts for the receipts of one test lane.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct LaneCounts {
    pub passed: usize,
    pub failed: usize,
}

/// Per-suite ran/failed/skipped totals extracted from a gate receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuiteTotals {
    pub ran: u64,
    pub failed: u64,
    pub skipped: u64,
}

/// Safe summary fields extracted from a single gate receipt file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegressionReceiptSummary {
    pub file: String,
    pub status: String,
    pub head: Option<String>,
    pub core_lane: Option<String>,
    pub suites: BTreeMap<String, SuiteTotals>,
    pub modified_ms: u64,
}

/// Response payload for `GET /v1/regression/summary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegressionSummaryResponse {
    pub schema_version: u8,
    pub ok: bool,
    pub available: bool,
    pub counts: RegressionCounts,
    /// `counts` split by `core_lane`; receipts without a lane count under `unknown`.
    pub lanes: BTreeMap<String, LaneCounts>,
    pub receipts: Vec<RegressionReceiptSummary>,
}

struct ReceiptCandidate {
    file: String,
    path: PathBuf,
    modified_ms: u64,
}

fn unavailable_summary() -> RegressionSummaryResponse {
    RegressionSummaryResponse {
        schema_version: SCHEMA_VERSION,
        ok: true,
        available: false,
        counts: RegressionCounts::empty(),
        lanes: BTreeMap::new(),
        receipts: Vec::new(),
    }
}

fn modified_ms_from_meta(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(EPOCH_FALLBACK_MS)
}

/// Same naming rule as the hook handoff snapshot: `<receipt>.json.<kind>.json` files (gate
/// bindings, shard reports, shard timings) describe a receipt and are not receipts.
fn is_receipt_filename(name: &str) -> bool {
    !name.starts_with(HIDDEN_PREFIX)
        && !SIDECAR_SUFFIXES.iter().any(|s| name.ends_with(s))
        && name
            .strip_suffix(RECEIPT_EXTENSION)
            .is_some_and(|stem| !stem.contains(RECEIPT_EXTENSION))
}

/// A gate queue cancellation record, which reports no test run. Without a status it must be
/// named or marked as one; any other object without a status is a damaged receipt.
fn is_non_receipt_record(file: &str, value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|obj| match obj.get("status") {
            None => {
                !obj.contains_key("suites")
                    && (file.starts_with(CANCEL_RECORD_PREFIX)
                        || CANCEL_RECORD_FIELDS.iter().any(|f| obj.contains_key(*f)))
            }
            Some(status) => status
                .as_str()
                .is_some_and(|s| CANCELLED_STATUSES.contains(&s)),
        })
}

fn parse_suite_totals(value: &Value) -> Option<BTreeMap<String, SuiteTotals>> {
    let obj = value.as_object()?;
    let mut out = BTreeMap::new();
    for (suite, counts_val) in obj {
        let counts_obj = counts_val.as_object()?;
        let ran = counts_obj.get("ran").and_then(Value::as_u64)?;
        let failed = counts_obj.get("failed").and_then(Value::as_u64)?;
        let skipped = counts_obj.get("skipped").and_then(Value::as_u64)?;
        out.insert(
            suite.clone(),
            SuiteTotals {
                ran,
                failed,
                skipped,
            },
        );
    }
    Some(out)
}

fn parse_receipt_summary(
    file: &str,
    modified_ms: u64,
    value: &Value,
) -> Option<RegressionReceiptSummary> {
    let obj = value.as_object()?;
    let status = obj.get("status").and_then(Value::as_str)?;
    if status != STATUS_PASSED && status != STATUS_FAILED {
        return None;
    }
    let head = obj
        .get("head")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let core_lane = obj
        .get("core_lane")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let suites = match obj.get("suites") {
        Some(suites_val) => parse_suite_totals(suites_val)?,
        None => BTreeMap::new(),
    };

    Some(RegressionReceiptSummary {
        file: file.to_string(),
        status: status.to_string(),
        head,
        core_lane,
        suites,
        modified_ms,
    })
}

/// Read and summarize up to [`MAX_REGRESSION_RECEIPTS`] newest receipts under
/// `<state_dir>/gates/receipts/`. Sidecars and cancellation records are not receipts and take
/// no slot in that sample. Fails closed on symlinks/reparse points and counts unreadable or
/// corrupt files without crashing.
pub fn summarize_receipts(state_dir: Option<&Path>) -> RegressionSummaryResponse {
    let Some(base_dir) = state_dir else {
        return unavailable_summary();
    };
    let receipts_dir = base_dir.join(GATES_DIR).join(RECEIPTS_DIR);
    if verify_dir_no_reparse(&receipts_dir).is_err() {
        return unavailable_summary();
    }
    match fs::symlink_metadata(&receipts_dir) {
        Ok(meta) if !is_reparse_or_symlink(&meta) && meta.is_dir() => {}
        Ok(_) => return unavailable_summary(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return unavailable_summary(),
        Err(_) => return unavailable_summary(),
    }

    let read_dir = match fs::read_dir(&receipts_dir) {
        Ok(rd) => rd,
        Err(_) => return unavailable_summary(),
    };

    let mut counts = RegressionCounts::empty();
    let mut candidates = Vec::new();

    for entry_res in read_dir {
        let Ok(entry) = entry_res else {
            counts.skipped_corrupt += 1;
            continue;
        };
        let os_name = entry.file_name();
        let Some(file_name) = os_name.to_str() else {
            continue;
        };
        if !is_receipt_filename(file_name) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            counts.skipped_corrupt += 1;
            continue;
        };
        if is_reparse_or_symlink(&meta) || !meta.is_file() {
            counts.skipped_corrupt += 1;
            continue;
        }
        candidates.push(ReceiptCandidate {
            file: file_name.to_string(),
            path,
            modified_ms: modified_ms_from_meta(&meta),
        });
    }

    candidates.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| b.file.cmp(&a.file))
    });
    candidates.truncate(MAX_REGRESSION_FILES_READ);

    let mut lanes: BTreeMap<String, LaneCounts> = BTreeMap::new();
    let mut receipts = Vec::with_capacity(candidates.len().min(MAX_REGRESSION_RECEIPTS));
    let mut sampled = ZERO_COUNT;
    for candidate in candidates {
        if sampled == MAX_REGRESSION_RECEIPTS {
            break;
        }
        // Undone below for a file that turns out not to be a receipt.
        sampled += 1;
        let Ok(raw_bytes) = read_bounded_no_follow(&candidate.path, MAX_RECEIPT_FILE_BYTES) else {
            counts.skipped_corrupt += 1;
            continue;
        };
        let trimmed = raw_bytes.strip_prefix(UTF8_BOM).unwrap_or(&raw_bytes);
        let Ok(parsed) = serde_json::from_slice::<Value>(trimmed) else {
            counts.skipped_corrupt += 1;
            continue;
        };
        if is_non_receipt_record(&candidate.file, &parsed) {
            sampled -= 1;
            continue;
        }
        let Some(summary) = parse_receipt_summary(&candidate.file, candidate.modified_ms, &parsed)
        else {
            counts.skipped_corrupt += 1;
            continue;
        };
        let lane = summary.core_lane.as_deref().unwrap_or(LANE_UNKNOWN);
        let lane_counts = lanes.entry(lane.to_string()).or_default();
        if summary.status == STATUS_PASSED {
            counts.passed += 1;
            lane_counts.passed += 1;
        } else {
            counts.failed += 1;
            lane_counts.failed += 1;
        }
        receipts.push(summary);
    }

    counts.total = receipts.len();
    RegressionSummaryResponse {
        schema_version: SCHEMA_VERSION,
        ok: true,
        available: true,
        counts,
        lanes,
        receipts,
    }
}

/// Handle `GET` / `HEAD` `/v1/regression/summary`.
pub(crate) fn respond_summary(state_dir: Option<&Path>) -> Response {
    let summary = summarize_receipts(state_dir);
    let value = serde_json::to_value(&summary).expect("serializable regression summary");
    json_response(HTTP_OK, &value)
}

#[cfg(test)]
mod tests;
