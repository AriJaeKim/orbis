use super::*;
use crate::reviews::{ReviewDiff, ReviewRequest, ReviewSource};
use crate::storage::tests::TempDir;
use serde_json::json;

struct Source;

impl ReviewSource for Source {
    fn review_diff(&self, input: &ReviewRequest) -> Result<ReviewDiff, WorktreeError> {
        Ok(ReviewDiff {
            repo_id: "repo-42".into(),
            base_sha: "a".repeat(40),
            head_sha: input.head_sha.clone(),
            packet: "diff".into(),
            binary_contents_unreviewed: false,
            submodule_contents_unreviewed: false,
            coverage_metadata_incomplete: false,
            truncated: false,
        })
    }
}

fn create(receipts: &ReviewReceipts) -> String {
    receipts
        .create(
            &Source,
            ReviewRequest {
                worktree_id: None,
                repo_ref: Some("default".into()),
                base_ref: "dev".into(),
                head_sha: "b".repeat(40),
                reviewer_profile: None,
                max_diff_bytes: None,
            },
            0,
        )
        .unwrap()
        .review_id
}

fn record() -> serde_json::Value {
    json!({"severity":"P0","rule_tag":"atomic-update","file_anchor":"src/state.rs",
        "finding":"A partial write can lose state","resolution":"Replace the file atomically"})
}

#[test]
fn bounded_deserialization_rejects_unknown_and_unsafe_fields() {
    for (key, value) in [
        ("severity", "critical"),
        ("unknown", "extra"),
        ("rule_tag", "MixedCase"),
        ("rule_tag", &"a".repeat(65)),
        ("rule_tag", "a/b"),
        ("file_anchor", "../outside"),
        ("file_anchor", "C:/absolute"),
        ("file_anchor", "/absolute"),
        ("file_anchor", "some/../file"),
        ("file_anchor", &"a".repeat(161)),
        ("finding", &"x".repeat(201)),
        ("resolution", &"y".repeat(201)),
        ("finding", "two\nlines"),
    ] {
        let mut raw = record();
        raw[key] = json!(value);
        assert!(
            serde_json::from_value::<ReviewFindingRecord>(raw).is_err(),
            "{key}={value}"
        );
    }
    let mut raw = record();
    raw["rule_tag"] = json!("a".repeat(64));
    raw["file_anchor"] = json!("b".repeat(160));
    raw["finding"] = json!("x".repeat(200));
    raw["resolution"] = json!("y".repeat(200));
    assert!(serde_json::from_value::<ReviewFindingRecord>(raw).is_ok());
}

#[test]
fn only_complete_repo_bound_second_round_accepts_distill_prior_p0_p1() {
    let receipts = ReviewReceipts::default();
    let id = create(&receipts);
    let accept = || receipts.distill_accepted_candidates(&id, 2, ReviewVerdict::Accept);
    assert!(accept().is_empty());
    let findings = serde_json::from_value(json!([record(),
        {"severity":"P1","rule_tag":"stale_head","file_anchor":"src/pr.rs","finding":"Validate the current head before dispatch"},
        {"severity":"P2","rule_tag":"style","file_anchor":"src/pr.rs","finding":"Trim whitespace"}
    ])).unwrap();
    assert!(receipts.record_revise_findings(&id, findings).unwrap());
    for (round, verdict) in [
        (1, ReviewVerdict::Accept),
        (2, ReviewVerdict::Recorded),
        (3, ReviewVerdict::Revise),
    ] {
        assert!(
            receipts
                .distill_accepted_candidates(&id, round, verdict)
                .is_empty()
        );
    }
    let candidates = accept();
    assert_eq!(candidates, accept());
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].nodes, ["repo-42", "atomic-update"]);
    assert_eq!(candidates[1].nodes, ["repo-42", "stale_head"]);
    assert!(candidates[0].claim.contains("Replace the file atomically"));
    let root = TempDir::new("review-delta");
    let path = root.path().join("coach-lessons.json");
    let results = receipts.propose_accepted_in_path(&path, &id, 2, ReviewVerdict::Accept);
    assert_eq!(results.len(), 2);
    for result in results {
        let proposal = result.unwrap();
        assert_eq!(proposal.proposer, "review-delta-distiller");
        assert_eq!(proposal.lesson.category, "review_delta");
        assert_eq!(proposal.lesson.state, "proposed");
    }
    receipts
        .lock()
        .unwrap()
        .by_id
        .get_mut(&id)
        .unwrap()
        .coverage_complete = false;
    assert!(accept().is_empty());
    {
        let mut store = receipts.lock().unwrap();
        let r = store.by_id.get_mut(&id).unwrap();
        r.coverage_complete = true;
        r.repo_id = None;
    }
    assert!(accept().is_empty());
}

#[test]
fn cap_and_eviction_are_tied_to_receipt_lifetime() {
    let receipts = ReviewReceipts::with_capacity(1);
    let id = create(&receipts);
    let f: ReviewFindingRecord = serde_json::from_value(record()).unwrap();
    assert!(
        receipts
            .record_revise_findings(&id, vec![f.clone(); 8])
            .unwrap()
    );
    assert!(
        receipts
            .record_revise_findings(&id, vec![f.clone(); 9])
            .is_err()
    );
    assert_eq!(receipts.lock().unwrap().revise_findings[&id].len(), 8);
    let next = create(&receipts);
    assert!(!receipts.record_revise_findings(&id, vec![f]).unwrap());
    assert!(receipts.lock().unwrap().revise_findings.is_empty());
    assert!(
        receipts
            .distill_accepted_candidates(&next, 2, ReviewVerdict::Accept)
            .is_empty()
    );
}
