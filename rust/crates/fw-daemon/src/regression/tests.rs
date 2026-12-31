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
    fs::write(
        dir.join("newer-fail.json.gate.json"),
        r#"{"schema_version":1}"#,
    )
    .unwrap();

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
fn shard_reports_and_cancellations_take_no_slot_in_the_sample() {
    let root = temp_root("fw-reg-non-receipts");
    let dir = receipts_path(&root);
    fs::create_dir_all(&dir).unwrap();
    const BASE_MTIME_SECS: u64 = 1_700_000_000;
    const CANCELLED_FILES: usize = 40;

    for idx in 0..MAX_REGRESSION_RECEIPTS {
        write_receipt_with_mtime(
            &dir,
            &format!("receipt-{idx:02}.json"),
            r#"{"status":"passed","suites":{}}"#,
            BASE_MTIME_SECS,
        );
    }
    // Newer than every receipt, so each would push one out if it were sampled.
    for (offset, name) in [
        "a.json.core-shards.json",
        "a.json.core-timings.json",
        "a.json.gate.json",
        "foo.gate.json",
        "a.sidecar.json",
        "a.meta.json",
    ]
    .iter()
    .enumerate()
    {
        let mtime = BASE_MTIME_SECS + 1_000 + offset as u64;
        write_receipt_with_mtime(&dir, name, r#"{"status":"failed","suites":{}}"#, mtime);
    }
    let cancelled = [
        r#"{"pr":7,"reason":"superseded"}"#,
        r#"{"status":"cancelled","suites":{}}"#,
        r#"{"status":"canceled"}"#,
    ];
    for idx in 0..CANCELLED_FILES {
        write_receipt_with_mtime(
            &dir,
            &format!("cancel-{idx:02}.json"),
            cancelled[idx % cancelled.len()],
            BASE_MTIME_SECS + 100 + idx as u64,
        );
    }

    let resp = summarize_receipts(Some(&root));
    assert_eq!(resp.counts.total, MAX_REGRESSION_RECEIPTS);
    assert_eq!(resp.counts.passed, MAX_REGRESSION_RECEIPTS);
    assert_eq!(resp.counts.failed, ZERO_COUNT);
    assert_eq!(resp.counts.skipped_corrupt, ZERO_COUNT);

    // A receipt that lost its status is damaged, not a cancellation.
    write_receipt_with_mtime(
        &dir,
        "damaged.json",
        r#"{"suites":{"core":{"ran":1,"failed":0,"skipped":0}}}"#,
        BASE_MTIME_SECS + 5_000,
    );
    let resp = summarize_receipts(Some(&root));
    assert_eq!(resp.counts.skipped_corrupt, 1);
    assert_eq!(resp.counts.total, MAX_REGRESSION_RECEIPTS - 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn objects_without_status_are_corrupt_unless_marked_cancelled() {
    let root = temp_root("fw-reg-no-status");
    let dir = receipts_path(&root);
    fs::create_dir_all(&dir).unwrap();
    for (name, body) in [
        ("empty.json", "{}"),
        ("truncated.json", r#"{"head":"abc"}"#),
        // Neither of these is a damaged receipt.
        (
            "stopped.json",
            r#"{"pr":7,"slot_released":false,"terminated_at":null}"#,
        ),
        ("cancel-7.json", r#"{"pr":7,"reason":"superseded"}"#),
        ("foo.gate.json", "{}"),
    ] {
        fs::write(dir.join(name), body).unwrap();
    }
    let resp = summarize_receipts(Some(&root));
    assert_eq!(resp.counts.skipped_corrupt, 2);
    assert_eq!(resp.counts.total, ZERO_COUNT);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn lanes_split_pass_and_fail_counts() {
    let root = temp_root("fw-reg-lanes");
    let dir = receipts_path(&root);
    fs::create_dir_all(&dir).unwrap();
    for (idx, body) in [
        r#"{"status":"passed","core_lane":"full_core"}"#,
        r#"{"status":"failed","core_lane":"full_core"}"#,
        r#"{"status":"passed","core_lane":"full_core"}"#,
        r#"{"status":"passed","core_lane":"fast_docs"}"#,
        r#"{"status":"failed"}"#,
        r#"{"status":"passed","core_lane":"  "}"#,
        r#"{"status":"passed","core_lane":" fast_docs "}"#,
    ]
    .iter()
    .enumerate()
    {
        fs::write(dir.join(format!("r{idx}.json")), body).unwrap();
    }
    let resp = summarize_receipts(Some(&root));
    let expected = [
        ("fast_docs", 2, 0),
        ("full_core", 2, 1),
        (LANE_UNKNOWN, 1, 1),
    ]
    .map(|(lane, passed, failed)| (lane.to_string(), LaneCounts { passed, failed }));
    assert_eq!(resp.lanes, BTreeMap::from(expected));
    let body = serde_json::to_value(&resp).unwrap();
    assert_eq!(body["lanes"]["full_core"]["failed"], 1);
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
