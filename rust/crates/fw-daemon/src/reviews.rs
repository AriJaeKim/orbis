use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    analytics_sqlite::{
        AnalyticsEmitter, AnalyticsEvent, ReviewOutcomeFact, ReviewVerdict, try_emit_global,
    },
    worktrees::{WorktreeError, WorktreeService},
};

pub(crate) const MAX_REVIEW_BODY_BYTES: usize = 4096;
pub(crate) const MAX_RECEIPTS: usize = 4096;
const PACKET_FORMAT_VERSION: &str = "review_diff_packet.v3";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewRequest {
    pub worktree_id: Option<String>,
    pub repo_ref: Option<String>,
    pub base_ref: String,
    pub head_sha: String,
    pub reviewer_profile: Option<String>,
    pub max_diff_bytes: Option<usize>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct ReviewReceipt {
    review_id: String,
    status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) repo_id: Option<String>,
    base_sha: String,
    head_sha: String,
    packet_format_version: String,
    coverage_complete: bool,
    #[serde(default)]
    binary_contents_unreviewed: bool,
    submodule_contents_unreviewed: bool,
    reviewer_profile: Option<String>,
    diff_sha256: String,
    truncated: bool,
    created_at_ms: i64,
}

#[derive(Debug, Default)]
struct ReceiptStore {
    by_id: HashMap<String, ReviewReceipt>,
    insertion_order: VecDeque<String>,
}

#[derive(Debug)]
pub(crate) struct ReviewReceipts {
    store: Mutex<ReceiptStore>,
    capacity: usize,
    analytics: Option<AnalyticsEmitter>,
}

impl Default for ReviewReceipts {
    fn default() -> Self {
        Self::with_capacity(MAX_RECEIPTS)
    }
}

pub(crate) fn valid_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

// Receipt consumers can use this when evaluating a full-review claim.
#[allow(dead_code)]
pub(crate) fn receipt_supports_full_review_claim(
    receipt: &ReviewReceipt,
    expected_repo_id: &str,
    expected_base_sha: &str,
    expected_head_sha: &str,
) -> bool {
    receipt.repo_id.as_deref() == Some(expected_repo_id)
        && receipt.coverage_complete
        && receipt.packet_format_version == PACKET_FORMAT_VERSION
        && receipt.base_sha == expected_base_sha
        && receipt.head_sha == expected_head_sha
}

impl ReviewReceipts {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        assert!(capacity > 0 && capacity <= MAX_RECEIPTS);
        Self {
            store: Mutex::default(),
            capacity,
            analytics: None,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn with_analytics(mut self, emitter: AnalyticsEmitter) -> Self {
        self.analytics = Some(emitter);
        self
    }

    fn emit_analytics(&self, event: AnalyticsEvent) {
        if let Some(emitter) = self.analytics.as_ref() {
            emitter.emit(event);
        } else {
            try_emit_global(event);
        }
    }

    pub fn create(
        &self,
        svc: &WorktreeService,
        input: ReviewRequest,
        created_at_ms: i64,
    ) -> Result<ReviewReceipt, WorktreeError> {
        if !valid_sha(&input.head_sha)
            || input.reviewer_profile.as_ref().is_some_and(|profile| {
                profile.is_empty()
                    || profile.len() > 64
                    || !profile.as_bytes()[0].is_ascii_alphanumeric()
                    || !profile
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        {
            return Err(WorktreeError::InvalidInput(
                "invalid head_sha or reviewer_profile".into(),
            ));
        }
        let diff = svc.review_diff(&input)?;
        let mut receipts = self.lock()?;
        let review_id = loop {
            let mut random = [0; 16];
            getrandom::fill(&mut random)
                .map_err(|_| io::Error::other("review ID generation failed"))?;
            let id = hex::encode(random);
            if !receipts.by_id.contains_key(&id) {
                break id;
            }
        };
        let receipt = ReviewReceipt {
            review_id: review_id.clone(),
            status: "recorded".to_owned(),
            repo_id: Some(diff.repo_id),
            base_sha: diff.base_sha,
            head_sha: diff.head_sha,
            packet_format_version: PACKET_FORMAT_VERSION.to_owned(),
            coverage_complete: !diff.truncated
                && !diff.coverage_metadata_incomplete
                && !diff.submodule_contents_unreviewed
                && !diff.binary_contents_unreviewed,
            binary_contents_unreviewed: diff.binary_contents_unreviewed,
            submodule_contents_unreviewed: diff.submodule_contents_unreviewed,
            reviewer_profile: input.reviewer_profile,
            diff_sha256: hex::encode(Sha256::digest(diff.packet.as_bytes())),
            truncated: diff.truncated,
            created_at_ms,
        };
        if receipts.by_id.len() == self.capacity {
            let oldest = receipts.insertion_order.pop_front().expect("store is full");
            receipts.by_id.remove(&oldest);
        }
        receipts.insertion_order.push_back(review_id.clone());
        receipts.by_id.insert(review_id, receipt.clone());
        drop(receipts);
        self.emit_analytics(AnalyticsEvent::ReviewOutcome(ReviewOutcomeFact {
            review_id: receipt.review_id.clone(),
            ts_ms: receipt.created_at_ms.max(0),
            repo: receipt.repo_id.clone().unwrap_or_else(|| "unknown".to_owned()),
            wave: "untagged".to_owned(),
            author_provider: "unknown".to_owned(),
            author_model: "unknown".to_owned(),
            author_family: "unknown".to_owned(),
            reviewer_family: receipt
                .reviewer_profile
                .clone()
                .unwrap_or_else(|| "unknown".to_owned()),
            task_class: "review".to_owned(),
            round_num: 1,
            coverage_complete: receipt.coverage_complete,
            verdict: ReviewVerdict::Recorded,
            turnaround_min: 0,
        }));
        Ok(receipt)
    }

    /// Record a blind-review verdict (`ACCEPT` / `REVISE`) for an existing receipt and emit a
    /// non-blocking fail-open analytics fact without blocking callers.
    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn record_verdict(
        &self,
        review_id: &str,
        author_provider: &str,
        author_model: &str,
        author_family: &str,
        reviewer_family: &str,
        task_class: &str,
        wave: &str,
        round_num: u32,
        verdict: ReviewVerdict,
        now_ms: i64,
    ) -> Result<bool, WorktreeError> {
        let Some(receipt) = self.get(review_id)? else {
            return Ok(false);
        };
        let turnaround_min = now_ms.saturating_sub(receipt.created_at_ms).max(0) as u64 / 60_000;
        self.emit_analytics(AnalyticsEvent::ReviewOutcome(ReviewOutcomeFact {
            review_id: format!("{review_id}:v{round_num}"),
            ts_ms: now_ms.max(0),
            repo: receipt.repo_id.unwrap_or_else(|| "unknown".to_owned()),
            wave: wave.to_owned(),
            author_provider: author_provider.to_owned(),
            author_model: author_model.to_owned(),
            author_family: author_family.to_owned(),
            reviewer_family: reviewer_family.to_owned(),
            task_class: task_class.to_owned(),
            round_num,
            coverage_complete: receipt.coverage_complete,
            verdict,
            turnaround_min,
        }));
        Ok(true)
    }

    pub fn get(&self, id: &str) -> Result<Option<ReviewReceipt>, WorktreeError> {
        Ok(self.lock()?.by_id.get(id).cloned())
    }

    fn lock(&self) -> io::Result<std::sync::MutexGuard<'_, ReceiptStore>> {
        self.store
            .lock()
            .map_err(|_| io::Error::other("review receipt store unavailable"))
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use serde_json::json;

    use super::*;
    use crate::worktrees::{
        WorktreeConfig,
        tests::{TempGitFixture, run_test_git},
    };

    fn request(repo_ref: &str, base: &str, head: &str) -> ReviewRequest {
        ReviewRequest {
            worktree_id: None,
            repo_ref: Some(repo_ref.into()),
            base_ref: base.into(),
            head_sha: head.into(),
            reviewer_profile: None,
            max_diff_bytes: None,
        }
    }

    #[test]
    fn identical_commits_in_distinct_repositories_do_not_share_review_claims() {
        let fix = TempGitFixture::new("fw-review-repo-binding");
        let other = fix.base.join("other-repo");
        let other_str = other.to_string_lossy().into_owned();
        let source_str = fix.repo.to_string_lossy().into_owned();
        run_test_git(
            &fix.repo,
            &["clone", "--no-hardlinks", &source_str, &other_str],
        );
        let head = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
        let head = head.trim();
        let svc = WorktreeService::with_allowed_repos(
            fix.worktree_root.clone(),
            vec![fix.repo.clone(), other.clone()],
            Some(fix.repo.clone()),
        )
        .unwrap();
        let receipts = ReviewReceipts::default();
        let first = receipts
            .create(&svc, request("default", head, head), 0)
            .unwrap();
        let second = receipts
            .create(&svc, request("other-repo", head, head), 0)
            .unwrap();

        assert_eq!(first.base_sha, second.base_sha);
        assert_eq!(first.head_sha, second.head_sha);
        assert_ne!(first.repo_id, second.repo_id);
        assert!(!receipt_supports_full_review_claim(
            &first,
            second.repo_id.as_deref().unwrap(),
            head,
            head
        ));
        let cross_repo_accepts = [
            receipt_supports_full_review_claim(
                &first,
                second.repo_id.as_deref().unwrap(),
                head,
                head,
            ),
            receipt_supports_full_review_claim(
                &second,
                first.repo_id.as_deref().unwrap(),
                head,
                head,
            ),
        ]
        .iter()
        .filter(|accepted| **accepted)
        .count();
        assert_eq!(cross_repo_accepts, 0);
        let alias = receipts
            .create(&svc, request("repo", head, head), 0)
            .unwrap();
        assert_eq!(first.repo_id, alias.repo_id);
    }

    #[test]
    fn linked_worktree_receipt_matches_configured_repository_id() {
        let fix = TempGitFixture::new("fw-review-linked-repo-binding");
        let base = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
        fs::write(fix.repo.join("README.md"), "next commit\n").unwrap();
        run_test_git(&fix.repo, &["commit", "-am", "second commit"]);
        let head = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
        let svc = WorktreeService::new(fix.worktree_root.clone(), fix.repo.clone()).unwrap();
        svc.create("linked", "review-linked", Some("HEAD"), None)
            .unwrap();
        let receipts = ReviewReceipts::default();
        let configured = receipts
            .create(&svc, request("default", base.trim(), head.trim()), 0)
            .unwrap();
        let linked = receipts
            .create(
                &svc,
                ReviewRequest {
                    worktree_id: Some("linked".into()),
                    repo_ref: None,
                    base_ref: base.trim().into(),
                    head_sha: head.trim().into(),
                    reviewer_profile: None,
                    max_diff_bytes: None,
                },
                0,
            )
            .unwrap();
        assert_eq!(configured.repo_id, linked.repo_id);
        assert!(receipt_supports_full_review_claim(
            &linked,
            configured.repo_id.as_deref().unwrap(),
            base.trim(),
            head.trim()
        ));
    }

    #[test]
    fn legacy_receipt_is_deserializable_but_not_repo_bound_evidence() {
        let fix = TempGitFixture::new("fw-review-legacy-receipt");
        let head = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
        let svc = WorktreeService::new(fix.worktree_root.clone(), fix.repo.clone()).unwrap();
        let receipt = ReviewReceipts::default()
            .create(&svc, request("default", head.trim(), head.trim()), 0)
            .unwrap();
        let mut legacy = serde_json::to_value(&receipt).unwrap();
        let expected_repo_id = legacy["repo_id"].as_str().unwrap().to_owned();
        legacy.as_object_mut().unwrap().remove("repo_id");
        let decoded: ReviewReceipt = serde_json::from_value(legacy).unwrap();

        assert_eq!(decoded.review_id, receipt.review_id);
        assert_eq!(decoded.repo_id, None);
        assert!(!receipt_supports_full_review_claim(
            &decoded,
            &expected_repo_id,
            head.trim(),
            head.trim()
        ));
        assert!(
            serde_json::to_value(decoded)
                .unwrap()
                .get("repo_id")
                .is_none()
        );
    }

    #[test]
    fn wire_receipt_contains_no_absolute_filesystem_paths() {
        let fix = TempGitFixture::new("fw-review-path-free-receipt");
        let head = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
        let svc = WorktreeService::new(fix.worktree_root.clone(), fix.repo.clone()).unwrap();
        let receipt = ReviewReceipts::default()
            .create(&svc, request("default", head.trim(), head.trim()), 0)
            .unwrap();
        let wire = serde_json::to_string(&receipt).unwrap();

        for path in [
            fix.base.as_path(),
            fix.repo.as_path(),
            fix.worktree_root.as_path(),
        ] {
            assert!(!wire.contains(&path.to_string_lossy().to_string()));
        }
        let fields: serde_json::Value = serde_json::from_str(&wire).unwrap();
        for value in fields
            .as_object()
            .unwrap()
            .values()
            .filter_map(|v| v.as_str())
        {
            assert!(
                !Path::new(value).is_absolute(),
                "absolute path leaked: {value}"
            );
            assert!(
                !(value.len() >= 3
                    && value.as_bytes()[0].is_ascii_alphabetic()
                    && value.as_bytes()[1] == b':'
                    && value.as_bytes()[2] == b'\\'),
                "Windows absolute path leaked: {value}"
            );
        }
    }

    #[test]
    fn binary_add_edit_and_delete_are_omitted_from_review_coverage() {
        let fix = TempGitFixture::new("fw-review-binary-coverage");
        let git = |args: &[&str]| run_test_git(&fix.repo, args).trim_end().to_owned();
        let svc = WorktreeService::new(fix.worktree_root.clone(), fix.repo.clone()).unwrap();
        let receipts = ReviewReceipts::default();
        let verify = |base: &str, head: &str, marker: &[u8]| {
            let diff = svc.review_diff(&request("default", base, head)).unwrap();
            assert!(diff.binary_contents_unreviewed);
            assert!(
                !diff
                    .packet
                    .as_bytes()
                    .windows(marker.len())
                    .any(|w| w == marker)
            );
            let receipt = receipts
                .create(&svc, request("default", base, head), 0)
                .unwrap();
            assert!(receipt.binary_contents_unreviewed);
            assert!(!receipt.coverage_complete);
            assert!(!receipt_supports_full_review_claim(
                &receipt,
                receipt.repo_id.as_deref().unwrap(),
                base,
                head
            ));
            let wire = serde_json::to_vec(&receipt).unwrap();
            assert!(!wire.windows(marker.len()).any(|w| w == marker));
            assert_eq!(wire.iter().filter(|b| **b == 0).count(), 0);
        };

        let base = git(&["rev-parse", "HEAD"]);
        let add_marker = b"binary-add-secret-\0-payload";
        fs::write(fix.repo.join("asset.bin"), add_marker).unwrap();
        git(&["add", "asset.bin"]);
        git(&["commit", "-m", "add binary"]);
        let added = git(&["rev-parse", "HEAD"]);
        verify(&base, &added, add_marker);

        let edit_marker = b"binary-edit-secret-\0-payload";
        fs::write(fix.repo.join("asset.bin"), edit_marker).unwrap();
        git(&["commit", "-am", "edit binary"]);
        let edited = git(&["rev-parse", "HEAD"]);
        verify(&added, &edited, edit_marker);

        fs::remove_file(fix.repo.join("asset.bin")).unwrap();
        git(&["commit", "-am", "delete binary"]);
        let deleted = git(&["rev-parse", "HEAD"]);
        verify(&edited, &deleted, edit_marker);
    }

    #[test]
    fn text_only_review_has_complete_binary_coverage() {
        let fix = TempGitFixture::new("fw-review-text-coverage");
        let git = |args: &[&str]| run_test_git(&fix.repo, args).trim_end().to_owned();
        let base = git(&["rev-parse", "HEAD"]);
        fs::write(fix.repo.join("notes.txt"), "ordinary text\n").unwrap();
        git(&["add", "notes.txt"]);
        git(&["commit", "-m", "add text"]);
        let head = git(&["rev-parse", "HEAD"]);
        let svc = WorktreeService::new(fix.worktree_root.clone(), fix.repo.clone()).unwrap();
        let receipt = ReviewReceipts::default()
            .create(&svc, request("default", &base, &head), 0)
            .unwrap();

        assert!(!receipt.binary_contents_unreviewed);
        assert!(receipt.coverage_complete);
        assert!(receipt_supports_full_review_claim(
            &receipt,
            receipt.repo_id.as_deref().unwrap(),
            &base,
            &head
        ));
    }

    #[test]
    fn review_receipts_report_gitlink_changes_without_submodule_checkouts() {
        let fix = TempGitFixture::new("fw-review-gitlinks");
        let git = |args: &[&str]| run_test_git(&fix.repo, args).trim_end().to_owned();
        let initial = git(&["rev-parse", "HEAD"]);
        let gitlink = |path: &str, byte: &str| {
            // These objects deliberately do not exist in any local checkout.
            let oid = byte.repeat(initial.len());
            git(&[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{oid},{path}"),
            ]);
            oid
        };
        let old = gitlink("updated", "1");
        let removed = gitlink("removed", "2");
        let mut modules = String::new();
        for path in ["updated", "removed", "added"] {
            modules.push_str(&format!(
                "[submodule \"{path}\"]\n\tpath = {path}\n\turl = https://example.invalid/{path}\n"
            ));
        }
        fs::write(fix.repo.join(".gitmodules"), modules).unwrap();
        git(&["add", ".gitmodules"]);
        git(&["commit", "-m", "base gitlinks"]);
        let base = git(&["rev-parse", "HEAD"]);

        let new = gitlink("updated", "3");
        let added = gitlink("added", "4");
        git(&["update-index", "--force-remove", "removed"]);
        // Include a marker lookalike to exercise the ordinary-file control.
        fs::write(
            fix.repo.join("README.md"),
            format!("Subproject commit {new}\n"),
        )
        .unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-m", "update gitlinks and readme"]);
        let head = git(&["rev-parse", "HEAD"]);

        git(&["config", "diff.ignoreSubmodules", "all"]);
        git(&["config", "diff.submodule", "log"]);
        let svc = WorktreeConfig::from_json(&json!({
            "enabled": true,
            "reviews_enabled": true,
            "worktree_root": fix.worktree_root,
            "default_repo": fix.repo,
        }))
        .unwrap()
        .build_service()
        .unwrap()
        .unwrap();
        let input = |base_ref: &str, head_sha: &str| ReviewRequest {
            worktree_id: None,
            repo_ref: Some("default".into()),
            base_ref: base_ref.into(),
            head_sha: head_sha.into(),
            reviewer_profile: None,
            max_diff_bytes: None,
        };
        let receipts = ReviewReceipts::default();
        let packet = svc.review_diff(&input(&base, &head)).unwrap();
        let file_patch = |path: &str| {
            packet
                .packet
                .split("diff --git ")
                .find(|patch| patch.starts_with(&format!("a/{path} b/{path}\n")))
                .unwrap_or_else(|| panic!("missing {path} patch: {}", packet.packet))
        };
        let updated = file_patch("updated");
        assert!(updated.contains(&format!("-Subproject commit {old}\n")));
        assert!(updated.contains(&format!("+Subproject commit {new}\n")));
        let addition = file_patch("added");
        assert!(addition.contains("new file mode 160000\n"));
        assert!(addition.contains(&format!("+Subproject commit {added}\n")));
        let removal = file_patch("removed");
        assert!(removal.contains("deleted file mode 160000\n"));
        assert!(removal.contains(&format!("-Subproject commit {removed}\n")));

        let receipt = receipts.create(&svc, input(&base, &head), 0).unwrap();
        assert!(!receipt.binary_contents_unreviewed);
        assert!(receipt.submodule_contents_unreviewed);
        assert!(!receipt.truncated);
        assert!(!receipt_supports_full_review_claim(
            &receipt,
            receipt.repo_id.as_deref().unwrap(),
            &base,
            &head
        ));
        assert_eq!(
            serde_json::to_value(receipt).unwrap()["submodule_contents_unreviewed"],
            true
        );

        // Compare to the previous Git behavior on an ordinary-file-only commit.
        git(&["update-index", "--force-remove", "added"]);
        gitlink("updated", "1");
        gitlink("removed", "2");
        git(&["commit", "-m", "restore base gitlinks"]);
        let ordinary_head = git(&["rev-parse", "HEAD"]);
        let previous = run_test_git(
            &fix.repo,
            &[
                "diff",
                "--patch",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--no-renames",
                "--ignore-submodules=all",
                &base,
                &ordinary_head,
                "--",
            ],
        );
        let ordinary = svc.review_diff(&input(&base, &ordinary_head)).unwrap();
        assert_eq!(ordinary.packet, previous);
        let receipt = receipts
            .create(&svc, input(&base, &ordinary_head), 0)
            .unwrap();
        assert!(!receipt.submodule_contents_unreviewed);
        assert!(receipt_supports_full_review_claim(
            &receipt,
            receipt.repo_id.as_deref().unwrap(),
            &base,
            &ordinary_head
        ));

        fs::write(fix.repo.join("aaa.txt"), "ordinary content\n".repeat(1024)).unwrap();
        git(&["add", "aaa.txt"]);
        gitlink("zsub", "5");
        git(&[
            "commit",
            "-m",
            "add large ordinary file and trailing gitlink",
        ]);
        let large_head = git(&["rev-parse", "HEAD"]);
        let mut request = input(&ordinary_head, &large_head);
        request.max_diff_bytes = Some(128);
        let receipt = receipts.create(&svc, request, 0).unwrap();
        assert!(receipt.truncated);
        assert!(!receipt.coverage_complete);
        assert!(!receipt.binary_contents_unreviewed);
        assert!(receipt.submodule_contents_unreviewed);

        for path in ["updated", "removed", "added"] {
            assert!(!fix.repo.join(path).exists());
        }
        assert!(!fix.repo.join(".git/modules").exists());
    }

    #[test]
    fn review_packet_context_is_stable_across_git_configurations() {
        let fix = TempGitFixture::new("fw-review-context");
        let git = |args: &[&str]| run_test_git(&fix.repo, args).trim_end().to_owned();
        let content = (0..120)
            .map(|line| format!("context line {line:03} {}", "x".repeat(100)))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(fix.repo.join("large.txt"), &content).unwrap();
        git(&["add", "large.txt"]);
        git(&["commit", "-m", "add large context file"]);
        let base = git(&["rev-parse", "HEAD"]);
        fs::write(
            fix.repo.join("large.txt"),
            content.replacen("context line 060", "changed line 060", 1),
        )
        .unwrap();
        git(&["commit", "-am", "change one line"]);
        let head = git(&["rev-parse", "HEAD"]);

        let svc = WorktreeConfig::from_json(&json!({
            "enabled": true,
            "reviews_enabled": true,
            "worktree_root": fix.worktree_root,
            "default_repo": fix.repo,
        }))
        .unwrap()
        .build_service()
        .unwrap()
        .unwrap();
        let input = |cap| ReviewRequest {
            worktree_id: None,
            repo_ref: Some("default".into()),
            base_ref: base.clone(),
            head_sha: head.clone(),
            reviewer_profile: None,
            max_diff_bytes: Some(cap),
        };
        let receipts = ReviewReceipts::default();

        git(&["config", "diff.context", "3"]);
        let context_three = receipts.create(&svc, input(8 * 1024), 0).unwrap();
        git(&["config", "diff.context", "60"]);
        let context_sixty = receipts.create(&svc, input(8 * 1024), 0).unwrap();

        assert_eq!(context_three.packet_format_version, "review_diff_packet.v3");
        assert_eq!(context_three.diff_sha256, context_sixty.diff_sha256);
        assert!(context_three.coverage_complete);
        assert!(context_sixty.coverage_complete);
        assert!(!context_three.truncated);
        assert!(!context_sixty.truncated);

        let tiny_cap = receipts.create(&svc, input(32), 0).unwrap();
        assert!(tiny_cap.truncated);
        assert!(!tiny_cap.coverage_complete);
    }

    #[test]
    fn review_analytics_emission_persists_verdicts_and_fails_open() {
        use crate::analytics_sqlite::{
            AnalyticsStore, AnalyticsWorker, GroupBy, ScorecardQuery, day_range_to_utc_ms,
        };
        use crate::storage::tests::TempDir;

        let fix = TempGitFixture::new("fw-review-analytics");
        let head = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
        let svc = WorktreeService::new(fix.worktree_root.clone(), fix.repo.clone()).unwrap();
        let state = TempDir::new("fw-review-analytics-state");
        let worker = AnalyticsWorker::spawn(state.path().to_path_buf());
        let receipts = ReviewReceipts::default().with_analytics(worker.emitter());
        let base_ms = day_range_to_utc_ms(20261225, 20261225).unwrap().0 + 60_000;

        let receipt = receipts
            .create(&svc, request("default", head.trim(), head.trim()), base_ms)
            .unwrap();
        assert!(
            receipts
                .record_verdict(
                    &receipt.review_id,
                    "anthropic",
                    "claude-opus-5-6",
                    "claude",
                    "gemini",
                    "rust",
                    "w3",
                    1,
                    ReviewVerdict::Accept,
                    base_ms + 600_000,
                )
                .unwrap()
        );
        worker.emitter().flush_for_test();
        let sc = AnalyticsStore::for_state_dir(state.path())
            .query_scorecard(&ScorecardQuery {
                window_label: "7d".into(),
                start_day: 20261220,
                end_day: 20261225,
                repo: None,
                group_by: GroupBy::None,
            })
            .unwrap();
        assert_eq!(sc.data_completeness.reviews_total, 1);
        assert_eq!(sc.kpis.first_pass_accept_rate, Some(1.0));

        // Disconnected emitter never blocks or fails receipt creation.
        let fail_open =
            ReviewReceipts::default().with_analytics(AnalyticsEmitter::disconnected_for_test());
        assert!(
            fail_open
                .create(&svc, request("default", head.trim(), head.trim()), base_ms)
                .is_ok()
        );
    }
}
