//! Read-only summary of recent gate/regression suite receipts under `<state_dir>/gates/receipts/`.

use std::{
    collections::BTreeMap,
    fs,
    io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use serde::Serialize;
use serde_json::Value;

use crate::http::{Response, SCHEMA_VERSION, json_response};
use crate::storage::{is_reparse_or_symlink, read as read_bounded_no_follow, verify_dir_no_reparse};

/// Primary API route for recent regression/gate receipt summaries.
pub const REGRESSION_SUMMARY_PATH: &str = "/v1/regression/summary";
/// Legacy `/api/*` alias for [`REGRESSION_SUMMARY_PATH`].
pub const LEGACY_REGRESSION_SUMMARY_PATH: &str = "/api/regression/summary";

/// Maximum number of newest `.json` receipt files inspected per request.
pub const MAX_REGRESSION_RECEIPTS: usize = 25;
const BYTES_PER_KIB: usize = 1024;
/// Maximum size in bytes allowed for a single receipt file.
pub const MAX_RECEIPT_FILE_BYTES: usize = 512 * BYTES_PER_KIB;

const GATES_DIR: &str = "gates";
const RECEIPTS_DIR: &str = "receipts";
const RECEIPT_EXTENSION: &str = ".json";
const SIDECAR_SUFFIX: &str = ".gate.json";
const HIDDEN_PREFIX: char = '.';
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";
const STATUS_PASSED: &str = "passed";
const STATUS_FAILED: &str = "failed";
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

fn is_receipt_filename(name: &str) -> bool {
    !name.starts_with(HIDDEN_PREFIX)
        && name.ends_with(RECEIPT_EXTENSION)
        && !name.ends_with(SIDECAR_SUFFIX)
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

/// Read and summarize up to [`MAX_REGRESSION_RECEIPTS`] newest `.json` files under
/// `<state_dir>/gates/receipts/`, failing closed on symlinks/reparse points and
/// counting unreadable or corrupt files without crashing.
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
    candidates.truncate(MAX_REGRESSION_RECEIPTS);

    let mut receipts = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let Ok(raw_bytes) = read_bounded_no_follow(&candidate.path, MAX_RECEIPT_FILE_BYTES) else {
            counts.skipped_corrupt += 1;
            continue;
        };
        let trimmed = raw_bytes.strip_prefix(UTF8_BOM).unwrap_or(&raw_bytes);
        let Ok(parsed) = serde_json::from_slice::<Value>(trimmed) else {
            counts.skipped_corrupt += 1;
            continue;
        };
        let Some(summary) = parse_receipt_summary(&candidate.file, candidate.modified_ms, &parsed)
        else {
            counts.skipped_corrupt += 1;
            continue;
        };
        if summary.status == STATUS_PASSED {
            counts.passed += 1;
        } else {
            counts.failed += 1;
        }
        receipts.push(summary);
    }

    counts.total = receipts.len();
    RegressionSummaryResponse {
        schema_version: SCHEMA_VERSION,
        ok: true,
        available: true,
        counts,
        receipts,
    }
}

/// Handle `GET` / `HEAD` `/v1/regression/summary` (and `/api/regression/summary`).
pub(crate) fn respond_summary(state_dir: Option<&Path>) -> Response {
    let summary = summarize_receipts(state_dir);
    let value = serde_json::to_value(&summary).expect("serializable regression summary");
    json_response(HTTP_OK, &value)
}

#[cfg(test)]
mod tests {
    use std::{fs::FileTimes, time::Duration};

    use super::*;
    use crate::storage::tests::temp_root;

    fn receipts_path(root: &Path) -> PathBuf {
        root.join(GATES_DIR).join(RECEIPTS_DIR)
    }

    fn write_receipt_with_mtime(dir: &Path, name: &str, body: &str, mtime_secs: u64) {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let ts = UNIX_EPOCH + Duration::from_secs(mtime_secs);
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(FileTimes::new().set_modified(ts)).unwrap();
    }

    #[test]
    fn missing_receipts_dir_returns_unavailable_empty_summary() {
        let root = temp_root("fw-reg-missing");
        let resp = summarize_receipts(Some(&root));
        assert!(resp.ok);
        assert!(!resp.available);
        assert_eq!(resp.counts, RegressionCounts::empty());
        assert!(resp.receipts.is_empty());

        let none_resp = summarize_receipts(None);
        assert!(none_resp.ok);
        assert!(!none_resp.available);
        assert_eq!(none_resp.counts, RegressionCounts::empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn valid_pass_and_fail_receipts_sorted_newest_first() {
        let root = temp_root("fw-reg-sorted");
        let dir = receipts_path(&root);
        fs::create_dir_all(&dir).unwrap();

        const OLDER_MTIME_SECS: u64 = 1_700_000_100;
        const NEWER_MTIME_SECS: u64 = 1_700_000_200;
        const EXPECTED_TOTAL: usize = 2;
        const EXPECTED_ONE: usize = 1;

        write_receipt_with_mtime(
            &dir,
            "older-pass.json",
            r#"{"status":"passed","head":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","core_lane":"full_core","suites":{"core":{"ran":10,"failed":0,"skipped":1}}}"#,
            OLDER_MTIME_SECS,
        );
        write_receipt_with_mtime(
            &dir,
            "newer-fail.json",
            r#"{"status":"failed","head":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","core_lane":"fast_rust","suites":{"core":{"ran":8,"failed":2,"skipped":0}}}"#,
            NEWER_MTIME_SECS,
        );
        // Sidecar should be ignored, not counted as corrupt.
        fs::write(dir.join("newer-fail.json.gate.json"), r#"{"schema_version":1}"#).unwrap();

        let resp = summarize_receipts(Some(&root));
        assert!(resp.ok);
        assert!(resp.available);
        assert_eq!(resp.counts.total, EXPECTED_TOTAL);
        assert_eq!(resp.counts.passed, EXPECTED_ONE);
        assert_eq!(resp.counts.failed, EXPECTED_ONE);
        assert_eq!(resp.counts.skipped_corrupt, ZERO_COUNT);
        assert_eq!(resp.receipts.len(), EXPECTED_TOTAL);
        assert_eq!(resp.receipts[0].file, "newer-fail.json");
        assert_eq!(resp.receipts[0].status, STATUS_FAILED);
        assert_eq!(resp.receipts[0].core_lane.as_deref(), Some("fast_rust"));
        assert_eq!(resp.receipts[0].suites["core"].failed, 2);
        assert_eq!(resp.receipts[1].file, "older-pass.json");
        assert_eq!(resp.receipts[1].status, STATUS_PASSED);
        assert_eq!(resp.receipts[1].suites["core"].ran, 10);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_json_and_oversized_files_are_skipped_safely() {
        let root = temp_root("fw-reg-corrupt");
        let dir = receipts_path(&root);
        fs::create_dir_all(&dir).unwrap();

        const VALID_MTIME_SECS: u64 = 1_700_000_300;
        const CORRUPT_MTIME_SECS: u64 = 1_700_000_301;
        const BAD_STATUS_MTIME_SECS: u64 = 1_700_000_302;
        const OVERSIZED_MTIME_SECS: u64 = 1_700_000_303;
        const EXPECTED_ONE: usize = 1;
        const EXPECTED_THREE: usize = 3;

        write_receipt_with_mtime(
            &dir,
            "valid.json",
            r#"{"status":"passed","head":"cccccccccccccccccccccccccccccccccccccccc","suites":{"core":{"ran":5,"failed":0,"skipped":0}}}"#,
            VALID_MTIME_SECS,
        );
        write_receipt_with_mtime(&dir, "corrupt.json", "{not valid json", CORRUPT_MTIME_SECS);
        write_receipt_with_mtime(
            &dir,
            "bad-status.json",
            r#"{"status":"unknown"}"#,
            BAD_STATUS_MTIME_SECS,
        );
        let oversized = vec![b' '; MAX_RECEIPT_FILE_BYTES + 1];
        fs::write(dir.join("oversized.json"), &oversized).unwrap();
        let ts = UNIX_EPOCH + Duration::from_secs(OVERSIZED_MTIME_SECS);
        fs::OpenOptions::new()
            .write(true)
            .open(dir.join("oversized.json"))
            .unwrap()
            .set_times(FileTimes::new().set_modified(ts))
            .unwrap();

        let resp = summarize_receipts(Some(&root));
        assert!(resp.available);
        assert_eq!(resp.counts.total, EXPECTED_ONE);
        assert_eq!(resp.counts.passed, EXPECTED_ONE);
        assert_eq!(resp.counts.failed, ZERO_COUNT);
        assert_eq!(resp.counts.skipped_corrupt, EXPECTED_THREE);
        assert_eq!(resp.receipts.len(), EXPECTED_ONE);
        assert_eq!(resp.receipts[0].file, "valid.json");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bounded_cap_keeps_only_newest_max_receipts() {
        let root = temp_root("fw-reg-cap");
        let dir = receipts_path(&root);
        fs::create_dir_all(&dir).unwrap();

        const EXTRA_FILES: usize = 5;
        const TOTAL_FILES: usize = MAX_REGRESSION_RECEIPTS + EXTRA_FILES;
        const BASE_MTIME_SECS: u64 = 1_700_000_000;

        for idx in 0..TOTAL_FILES {
            let name = format!("receipt-{idx:02}.json");
            let body = format!(r#"{{"status":"passed","head":"{idx:040x}","suites":{{}}}}"#);
            write_receipt_with_mtime(&dir, &name, &body, BASE_MTIME_SECS + idx as u64);
        }

        let resp = summarize_receipts(Some(&root));
        assert!(resp.available);
        assert_eq!(resp.counts.total, MAX_REGRESSION_RECEIPTS);
        assert_eq!(resp.counts.passed, MAX_REGRESSION_RECEIPTS);
        assert_eq!(resp.receipts.len(), MAX_REGRESSION_RECEIPTS);
        let newest_expected = format!("receipt-{:02}.json", TOTAL_FILES - 1);
        let oldest_kept_expected = format!("receipt-{EXTRA_FILES:02}.json");
        assert_eq!(resp.receipts.first().unwrap().file, newest_expected);
        assert_eq!(resp.receipts.last().unwrap().file, oldest_kept_expected);
        let _ = fs::remove_dir_all(&root);
    }
}
