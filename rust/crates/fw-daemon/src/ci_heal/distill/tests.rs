use super::*;
use crate::ci_heal::{BudgetStore, classify_log};
use crate::coach_lessons::load_snapshot_from_path;
use crate::storage::tests::TempDir;
use chrono::Utc;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const PR: &str = "https://github.com/acme/orbis/pull/7";

fn repair(c: &Classification) -> ResolvedRepairInput<'_> {
    ResolvedRepairInput {
        repo_slug: "acme/orbis",
        pr_number: 7,
        job_name: "rust tests",
        classification: c,
        failing_head_sha: SHA,
        resolved_head_sha: NEXT,
        ci_green_after_repair: true,
        changed_paths: &["src/lib.rs"],
        repair_diff: "@@ -1 +1 @@\n-old\n+fixed",
    }
}

#[test]
fn only_eligible_repairs_with_distinct_valid_green_heads() {
    for log in ["sqlite_busy", "502 bad gateway", "unknown"] {
        let c = classify_log(log);
        assert_eq!(distill_resolved_repair(&repair(&c)), Ok(None));
    }
    let c = classify_log("test result: FAILED");
    let mut input = repair(&c);
    input.ci_green_after_repair = false;
    assert_eq!(distill_resolved_repair(&input), Ok(None));
    for bad in [SHA, &SHA.to_uppercase(), "bad", &"z".repeat(64)] {
        let mut input = repair(&c);
        input.resolved_head_sha = bad;
        assert_eq!(distill_resolved_repair(&input), Ok(None));
    }
    let long = "b".repeat(64);
    let mut input = repair(&c);
    input.resolved_head_sha = &long;
    assert!(distill_resolved_repair(&input).unwrap().is_some());
    input.failing_head_sha = "bad";
    assert_eq!(distill_resolved_repair(&input), Ok(None));
}

#[test]
fn rechecks_entire_diff_and_all_paths_before_limiting_output() {
    let c = classify_log("test result: FAILED");
    let mut input = repair(&c);
    for diff in [
        "+#[ignore]",
        "-#[test]\n-fn important() {}",
        "+++ b/.github/workflows/ci.yml",
    ] {
        input.repair_diff = diff;
        assert!(distill_resolved_repair(&input).is_err(), "{diff}");
    }
    input.repair_diff = "+fixed";
    input.changed_paths = &["a", "b", "c", "d", "e", "f", "tools/file_size_policy.json"];
    assert!(matches!(
        distill_resolved_repair(&input),
        Err(RepairPolicyViolation::FileSizeCapEditForbidden { .. })
    ));
    input.changed_paths = &["C:/outside"];
    assert_eq!(distill_resolved_repair(&input), Ok(None));
}

#[test]
fn fixed_vocabulary_discards_log_prose_and_limits_nodes_and_files() {
    let mut c = classify_log("test result: FAILED secret_log_prose");
    let mut input = repair(&c);
    input.changed_paths = &["a", "b", "c", "d", "e", "f", "omitted"];
    input.job_name = "   rust\n tests  ";
    let req = distill_resolved_repair(&input).unwrap().unwrap();
    assert_eq!(req, distill_resolved_repair(&input).unwrap().unwrap());
    assert_eq!(req.proposer, "ci-heal-distiller");
    assert_eq!(req.category, "ci_heal");
    assert_eq!(req.op.as_deref(), Some("add_check_step"));
    assert_eq!(req.nodes, ["acme/orbis", &c.matched_rule, "rust tests"]);
    assert_eq!(
        req.claim,
        format!("{} Check changes in a, b, c, d, e, f", c.summary)
    );
    assert!(!format!("{req:?}").contains("secret_log_prose"));
    assert_eq!(
        req.note.unwrap(),
        format!("PR #7: {SHA} -> {NEXT} ({})", c.matched_rule)
    );
    c.summary = "untrusted summary".into();
    assert_eq!(distill_resolved_repair(&repair(&c)), Ok(None));
}

#[test]
fn settlement_only_proposes_once_and_reports_duplicate_without_reopening() {
    let root = TempDir::new("ci-distill");
    let path = root.path().join("coach-lessons.json");
    let c = classify_log("test result: FAILED");
    let input = repair(&c);
    let budget = BudgetStore::new(None).unwrap();
    let now = Utc::now();
    let complete = || budget.complete_repair(&input, Some(&path), now).unwrap();
    assert_eq!(complete(), RepairCompletion::NoActiveAttempt);
    assert!(!path.exists());
    let start = || {
        assert!(
            budget
                .try_consume_repair(PR, SHA, input.job_name, now)
                .unwrap()
                .is_allowed()
        )
    };
    start();
    assert_eq!(complete(), RepairCompletion::Proposed("L000001".into()));
    start();
    assert_eq!(
        complete(),
        RepairCompletion::ProposalRefused(CoachWriteError::DuplicateLesson)
    );
    assert_eq!(complete(), RepairCompletion::NoActiveAttempt);
    let snap = load_snapshot_from_path(&path, None).unwrap();
    assert_eq!(snap.lessons.len(), 1);
    assert_eq!(snap.lessons[0].state, "proposed");
}

#[test]
fn stale_and_opted_out_repairs_do_not_write() {
    let root = TempDir::new("ci-no-proposal");
    let path = root.path().join("coach-lessons.json");
    let c = classify_log("test result: FAILED");
    let input = repair(&c);
    let budget = BudgetStore::new(None).unwrap();
    let now = Utc::now();
    assert!(
        budget
            .try_consume_repair(PR, SHA, input.job_name, now)
            .unwrap()
            .is_allowed()
    );
    assert_eq!(
        budget.complete_repair(&input, None, now).unwrap(),
        RepairCompletion::Completed
    );
    assert!(!path.exists());
    assert!(
        budget
            .try_consume_repair(PR, SHA, input.job_name, now)
            .unwrap()
            .is_allowed()
    );
    budget.observe_head_sha(PR, NEXT, now).unwrap();
    assert_eq!(
        budget.complete_repair(&input, Some(&path), now).unwrap(),
        RepairCompletion::NoActiveAttempt
    );
    assert!(!path.exists());
}
