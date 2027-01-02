//! Patch budgets, deadlines, registry lookups and cache invalidation.

use super::{TempGitFixture, run_test_git};
use crate::worktrees::diff::{
    DiffMetadata, process_combined_diff_output, process_status_output, run_worktree_diff_commands,
    split_patch_with_stat, worktree_diff,
};
use crate::worktrees::git::{git_command, git_timed_out, run_git_bounded};
use crate::worktrees::lifecycle::{create_worktree, registered_worktree_metadata};
use crate::worktrees::service::WorktreeService;
use crate::worktrees::{
    BEFORE_DIFF_METADATA_HOOK, BEFORE_DIFF_PHASE_HOOK, DEFAULT_DIFF_MAX_BYTES, DEFAULT_GIT_TIMEOUT,
    DIFF_CACHE_TTL, MAX_STAT_BYTES, MAX_STATUS_BYTES, MAX_STDERR_BYTES, STAT_BYTES_OVERRIDE,
    WORKTREE_LIST_LAUNCHES, WorktreeError,
};
use fw_core::secrets;
use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

struct StatCapOverride;
impl StatCapOverride {
    fn set(cap: usize) -> Self {
        STAT_BYTES_OVERRIDE.with(|c| c.set(Some(cap)));
        Self
    }
}
impl Drop for StatCapOverride {
    fn drop(&mut self) {
        STAT_BYTES_OVERRIDE.with(|c| c.set(None));
    }
}

#[test]
fn worktree_status_shows_utf8_rename_and_untracked_paths_with_spaces() {
    let fix = TempGitFixture::new("fw-wt-utf8-status");
    run_test_git(&fix.repo, &["config", "core.quotepath", "true"]);
    run_test_git(&fix.repo, &["mv", "README.md", "東京 📝.md"]);
    fs::write(fix.repo.join("新しい file.txt"), "new\n").unwrap();

    let snapshot = worktree_diff(&fix.repo, None).unwrap();
    assert_eq!(
        snapshot.status,
        "R  README.md -> 東京 📝.md\n?? 新しい file.txt\n"
    );
    assert!(!snapshot.status_truncated);
}

#[test]
fn porcelain_status_keeps_paths_together_and_escapes_control_characters() {
    let bytes = " R  新\t名 📝\0旧 name\0C  copy\0a\n?? fake\0 M file with spaces \0";
    let (status, truncated) = process_status_output(bytes.as_bytes(), false);
    assert_eq!(
        status,
        " R 旧 name -> \" 新\\t名 📝\"\nC  \"a\\n?? fake\" -> copy\n M file with spaces \n"
    );
    assert!(!truncated);
}

#[test]
fn porcelain_status_distinguishes_invalid_bytes_from_literal_octal_and_unicode() {
    let mut bytes = "R  東京".as_bytes().to_vec();
    bytes.extend_from_slice(b"\xff\t\0old\xfe\0?? \\377\0?? \xff\0");
    bytes.extend_from_slice("?? \u{fffd}\0".as_bytes());
    let (status, truncated) = process_status_output(&bytes, false);
    assert!(!truncated);
    assert_eq!(
        status,
        "R  \"old\\376\" -> \"東京\\377\\t\"\n?? \"\\\\377\"\n?? \"\\377\"\n?? \u{fffd}\n"
    );
}

#[test]
fn porcelain_status_quotes_literal_arrows_once_on_both_rename_endpoints() {
    let (status, truncated) =
        process_status_output(b"R  new -> name\0old -> name\t\0?? a -> b\0", false);
    assert!(!truncated);
    assert_eq!(
        status,
        "R  \"old -> name\\t\" -> \"new -> name\"\n?? \"a -> b\"\n"
    );
}

#[test]
fn porcelain_status_disambiguates_arrows_at_rename_boundaries() {
    let (status, truncated) =
        process_status_output(b"R  b\0a ->\0R  -> b\0a\0C  ->\0a->b\0", false);
    assert!(!truncated);
    assert_eq!(
        status,
        "R  \"a ->\" -> b\nR  a -> \"-> b\"\nC  a->b -> \"->\"\n"
    );
}

#[test]
fn porcelain_status_redacts_url_and_key_value_credentials_before_escaping() {
    for boundary in [b'\t', b'\n', 0x01, 0x7f, 0xff] {
        for credential in [
            "https://user:fixture-value@example.invalid/file",
            "client_secret: fixture-value",
            "password=fixture-value",
        ] {
            let mut raw = b"R  safe\0old".to_vec();
            raw.push(boundary);
            raw.extend_from_slice(credential.as_bytes());
            raw.extend_from_slice(b"\0?? after\0");
            let (status, truncated) = process_status_output(&raw, false);
            assert!(!truncated);
            assert_eq!(
                status,
                format!("R  {} -> safe\n?? after\n", secrets::REDACTED)
            );
        }
    }
}

#[test]
fn patch_hunks_distinguish_invalid_content_from_literal_octal_text() {
    let raw = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1,2 @@\n\
                -\xff\n+\\377\n--- a/\xff\n+++ b/\\377\n\
                diff --git a/g\xfe b/g\xfe\n--- a/g\xfe\n+++ b/g\xfe\n";
    let patch = process_combined_diff_output(raw, false, 1024, 1024);
    assert!(!patch.truncated);
    assert!(
        patch
            .diff
            .contains("-\u{fffd}\n+\\377\n--- a/\u{fffd}\n+++ b/\\377\n")
    );
    assert!(
        patch
            .diff
            .ends_with("diff --git a/g\\376 b/g\\376\n--- a/g\\376\n+++ b/g\\376\n")
    );
}

#[test]
fn combined_diff_escapes_invalid_path_bytes_before_applying_display_limits() {
    let raw = b" a\xff | 1 +\n\ndiff --git a/a\xff b/a\xff\n+++ b/a\xff\n";
    let full = process_combined_diff_output(raw, false, 1024, 1024);
    assert_eq!(full.diff_stat, " a\\377 | 1 +\n");
    assert_eq!(full.diff, "diff --git a/a\\377 b/a\\377\n+++ b/a\\377\n");
    let capped = process_combined_diff_output(raw, false, 11, full.diff.len() - 1);
    assert!(capped.stat_truncated && capped.truncated);
    assert_eq!(capped.diff.len(), full.diff.len() - 1);
}

#[test]
fn invalid_byte_escapes_never_restore_secrets_or_incomplete_patch_lines() {
    let token = ["ghp_", "0123456789abcdef0123456789"].concat();
    let mut raw = b"diff --git a/a\xff b/a\xff\n+++ b/\xfe".to_vec();
    raw.extend_from_slice(token.as_bytes());
    raw.extend_from_slice(b"\n+partial\xff");
    let diff = process_combined_diff_output(&raw, true, 1024, 1024);
    assert!(diff.truncated);
    assert_eq!(
        diff.diff,
        format!("diff --git a/a\\377 b/a\\377\n{}\n", secrets::REDACTED)
    );
    let mut status = b"?? \xff".to_vec();
    status.extend_from_slice(token.as_bytes());
    status.push(0);
    let (text, _) = process_status_output(&status, false);
    assert!(text.contains(secrets::REDACTED));
    assert!(!text.contains(&token));
}

#[test]
fn porcelain_status_redacts_and_drops_partial_records_at_both_byte_limits() {
    let token = ["ghp_", "0123456789abcdef0123456789"].concat();
    for tail in ["?? partial\n", "R  new\0", "R  new\0old\npartial"] {
        let bytes = format!(" M keep\0?? {token}\0{tail}");
        let (status, truncated) = process_status_output(bytes.as_bytes(), true);
        assert!(truncated);
        assert!(status.starts_with(" M keep\n"));
        assert!(status.contains(secrets::REDACTED));
        assert!(!status.contains(&token));
        assert_eq!(status.lines().count(), 2);
    }
    let expanded = format!(" M keep\0?? {}\0", "\t".repeat(MAX_STATUS_BYTES / 2));
    assert_eq!(
        process_status_output(expanded.as_bytes(), false),
        (" M keep\n".to_owned(), true)
    );
}

#[test]
fn combined_diff_matches_legacy_stat_and_patch_byte_for_byte_including_utf8_and_binary() {
    let fix = TempGitFixture::new("fw-wt-combined-eq");
    let utf8_name = "café_日本語.txt";
    let bin_name = "blob.bin";
    fs::write(fix.repo.join(utf8_name), "line one\n").unwrap();
    fs::write(fix.repo.join(bin_name), [0u8, 1, 2, 3, 255]).unwrap();
    run_test_git(&fix.repo, &["add", utf8_name, bin_name]);
    run_test_git(&fix.repo, &["commit", "-m", "add utf8 and binary"]);

    let info = create_worktree(
        &fix.repo,
        &fix.worktree_root,
        "wt_eq",
        "feat/combined-eq",
        "main",
    )
    .unwrap();
    let wt_path = PathBuf::from(&info.path);

    // Clean worktree: empty diff produces empty stat and patch with no truncation.
    let clean = worktree_diff(&wt_path, None).unwrap();
    assert_eq!(clean.diff_stat, "");
    assert_eq!(clean.diff, "");
    assert!(!clean.stat_truncated);
    assert!(!clean.truncated);

    // Modify ASCII text, multibyte UTF-8 filename, and binary file.
    fs::write(wt_path.join("README.md"), "hello world\nupdated line\n").unwrap();
    fs::write(wt_path.join(utf8_name), "line one\nrésumé 東京\n").unwrap();
    fs::write(wt_path.join(bin_name), [0u8, 9, 8, 7, 6, 5, 255]).unwrap();

    let canonical_wt = fs::canonicalize(&wt_path).unwrap();
    let mut legacy_stat_cmd = git_command(&canonical_wt);
    legacy_stat_cmd.args([
        "-c",
        "core.quotepath=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--ignore-submodules=all",
        "--stat",
        "--",
    ]);
    let legacy_stat = run_git_bounded(legacy_stat_cmd, MAX_STAT_BYTES, MAX_STDERR_BYTES)
        .unwrap()
        .stdout;

    let mut legacy_patch_cmd = git_command(&canonical_wt);
    legacy_patch_cmd.args([
        "-c",
        "core.quotepath=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--ignore-submodules=all",
        "--",
    ]);
    let legacy_patch = run_git_bounded(legacy_patch_cmd, DEFAULT_DIFF_MAX_BYTES, MAX_STDERR_BYTES)
        .unwrap()
        .stdout;

    let combined = worktree_diff(&wt_path, None).unwrap();
    assert!(!combined.stat_truncated);
    assert!(!combined.truncated);
    assert_eq!(
        combined.diff_stat.as_bytes(),
        legacy_stat.as_slice(),
        "combined diff_stat must be byte-equivalent to legacy git diff --stat"
    );
    assert_eq!(
        combined.diff.as_bytes(),
        legacy_patch.as_slice(),
        "combined diff must be byte-equivalent to legacy git diff"
    );
    assert!(combined.diff_stat.contains(utf8_name));
    assert!(combined.diff.contains(utf8_name));
    assert!(combined.diff_stat.contains("Bin"));
    assert!(combined.diff.contains("Binary files"));
}

#[test]
fn run_worktree_diff_uses_single_git_diff_invocation() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fix = TempGitFixture::new("fw-wt-single-diff");
    let info = create_worktree(
        &fix.repo,
        &fix.worktree_root,
        "wt_single",
        "feat/single-diff",
        "main",
    )
    .unwrap();
    let wt_path = fs::canonicalize(&info.path).unwrap();
    fs::write(
        wt_path.join("README.md"),
        "hello world\nsingle invocation\n",
    )
    .unwrap();

    let invocations = AtomicUsize::new(0);
    let diff = run_worktree_diff_commands(
        || {
            invocations.fetch_add(1, Ordering::SeqCst);
            git_command(&wt_path)
        },
        DEFAULT_DIFF_MAX_BYTES,
        || Ok(DEFAULT_GIT_TIMEOUT),
    )
    .unwrap();

    assert_eq!(
        invocations.load(Ordering::SeqCst),
        3,
        "expected config, status and one combined diff"
    );
    assert!(diff.diff_stat.contains("README.md"));
    assert!(diff.diff.contains("+single invocation"));
}

#[test]
fn diff_request_deadline_prevents_later_phase_launches() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fix = TempGitFixture::new("fw-wt-diff-request-deadline");
    let info = create_worktree(
        &fix.repo,
        &fix.worktree_root,
        "wt_deadline",
        "feat/deadline",
        "main",
    )
    .unwrap();
    let wt_path = fs::canonicalize(&info.path).unwrap();
    let launches = AtomicUsize::new(0);
    BEFORE_DIFF_PHASE_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|| thread::sleep(Duration::from_millis(120))));
    });

    let timeout = Duration::from_millis(200);
    let started = Instant::now();
    let result = run_worktree_diff_commands(
        || {
            launches.fetch_add(1, Ordering::SeqCst);
            git_command(&wt_path)
        },
        DEFAULT_DIFF_MAX_BYTES,
        || {
            timeout
                .checked_sub(started.elapsed())
                .filter(|remaining| !remaining.is_zero())
                .ok_or_else(|| git_timed_out(timeout))
        },
    );
    let elapsed = started.elapsed();
    BEFORE_DIFF_PHASE_HOOK.with(|slot| {
        slot.borrow_mut().take();
    });

    assert!(matches!(result, Err(WorktreeError::TimedOut(_))));
    assert_eq!(
        launches.load(Ordering::SeqCst),
        1,
        "later Git phases must not launch"
    );
    assert!(elapsed >= Duration::from_millis(200));
    // Allow scheduler and child-process teardown jitter from the parallel full-suite run;
    // the isolated test normally returns within the requested 250-350ms envelope.
    assert!(
        elapsed <= Duration::from_millis(750),
        "elapsed: {elapsed:?}"
    );
}

#[test]
fn oversized_stat_and_oversized_patch_truncate_independently_and_preserve_utf8() {
    let fix = TempGitFixture::new("fw-wt-indep-trunc");
    let utf8_a = "αβγ_文件一.txt";
    let utf8_b = "δεζ_文件二.txt";
    fs::write(fix.repo.join(utf8_a), "a\n").unwrap();
    fs::write(fix.repo.join(utf8_b), "b\n").unwrap();
    run_test_git(&fix.repo, &["add", utf8_a, utf8_b]);
    run_test_git(&fix.repo, &["commit", "-m", "add utf8 files"]);

    let info = create_worktree(
        &fix.repo,
        &fix.worktree_root,
        "wt_trunc",
        "feat/indep-trunc",
        "main",
    )
    .unwrap();
    let wt_path = PathBuf::from(&info.path);
    fs::write(wt_path.join(utf8_a), "a\nchanged a\n").unwrap();
    fs::write(wt_path.join(utf8_b), "b\nchanged b\n").unwrap();

    // 1. Oversized stat only: small stat cap cuts diff_stat cleanly on a UTF-8 boundary,
    //    while patch stays complete and untruncated.
    {
        let _stat_cap = StatCapOverride::set(20);
        let res = worktree_diff(&wt_path, Some(DEFAULT_DIFF_MAX_BYTES)).unwrap();
        assert!(res.stat_truncated, "expected stat_truncated=true");
        assert!(res.diff_stat.len() <= 20);
        assert!(
            !res.truncated,
            "patch should remain untruncated when only stat exceeds cap"
        );
        assert!(res.diff.contains("+changed a"));
        assert!(res.diff.contains("+changed b"));
    }

    // 2. Oversized patch only: full stat preserved, patch truncated to cap.
    let res_patch = worktree_diff(&wt_path, Some(48)).unwrap();
    assert!(!res_patch.stat_truncated);
    assert!(res_patch.diff_stat.contains(utf8_a));
    assert!(res_patch.diff_stat.contains(utf8_b));
    assert!(res_patch.truncated);
    assert!(res_patch.diff.len() <= 48);
}

#[test]
fn split_and_process_combined_diff_handles_edge_cases_and_redaction() {
    // Filename literally starting with "diff --git " in stat still has a leading space,
    // so split_patch_with_stat must not split prematurely.
    let fake_tok = ["sk", "-ant-", "0123456789abcdef0123"].concat();
    let synthetic = format!(
        " diff --git decoy.txt | 1 +\n 1 file changed, 1 insertion(+)\n\ndiff --git a/diff --git decoy.txt b/diff --git decoy.txt\n+tok = {fake_tok}\n"
    );
    let (raw_stat, raw_patch, found) = split_patch_with_stat(synthetic.as_bytes());
    assert!(found);
    assert_eq!(
        raw_stat,
        b" diff --git decoy.txt | 1 +\n 1 file changed, 1 insertion(+)\n"
    );
    assert!(raw_patch.starts_with(b"diff --git a/diff --git decoy.txt"));

    let processed = process_combined_diff_output(synthetic.as_bytes(), false, 1024, 1024);
    assert!(!processed.stat_truncated);
    assert!(!processed.truncated);
    assert!(!processed.diff.contains(&fake_tok));
    assert!(processed.diff.contains(secrets::REDACTED));

    // Combined stream truncated inside an oversized stat before any patch header appears:
    // stat_truncated, truncated, and patch_budget_starved must all be true, and incomplete trailing line dropped.
    let cut_stat = format!(" file1.txt | 1 +\n file2_{fake_tok}");
    let cut_out = process_combined_diff_output(cut_stat.as_bytes(), true, 64, 256);
    assert!(cut_out.stat_truncated);
    assert!(cut_out.truncated);
    assert!(cut_out.patch_budget_starved);
    assert_eq!(cut_out.diff_stat, " file1.txt | 1 +\n");
    assert!(!cut_out.diff_stat.contains(&fake_tok));
    assert_eq!(cut_out.diff, "");
}

#[test]
fn oversized_stat_overflowing_combined_budget_still_returns_patch() {
    let fix = TempGitFixture::new("fw-wt-stat-overflow-patch");
    for i in 0..40 {
        let name = format!("long_filename_segment_for_stat_overflow_{i:02}.txt");
        fs::write(fix.repo.join(&name), format!("line {i}\n")).unwrap();
    }
    run_test_git(&fix.repo, &["add", "."]);
    run_test_git(&fix.repo, &["commit", "-m", "add files"]);

    let info = create_worktree(
        &fix.repo,
        &fix.worktree_root,
        "wt_overflow",
        "feat/stat-overflow",
        "main",
    )
    .unwrap();
    let wt_path = PathBuf::from(&info.path);
    for i in 0..40 {
        let name = format!("long_filename_segment_for_stat_overflow_{i:02}.txt");
        fs::write(wt_path.join(&name), format!("changed {i}\n")).unwrap();
    }

    // Force tiny stat cap + tiny patch cap so stat alone exceeds combined_read_cap
    // (or starves patch), verifying fallback plain `git diff` still returns patch bytes.
    let _guard = StatCapOverride::set(32);
    let res = worktree_diff(&wt_path, Some(128)).unwrap();
    assert!(res.stat_truncated);
    assert!(res.diff_stat.len() <= 32);
    assert!(
        !res.diff.is_empty(),
        "patch must not be empty when stat overflows"
    );
    assert!(res.diff.starts_with("diff --git "));
    assert!(res.diff.len() <= 128);
}

struct WorktreeListCounter;

impl WorktreeListCounter {
    fn start() -> Self {
        WORKTREE_LIST_LAUNCHES.with(|count| count.set(0));
        Self
    }

    fn count(&self) -> usize {
        WORKTREE_LIST_LAUNCHES.with(std::cell::Cell::get)
    }
}

impl Drop for WorktreeListCounter {
    fn drop(&mut self) {
        WORKTREE_LIST_LAUNCHES.with(|count| count.set(0));
    }
}

struct BeforeDiffMetadataHook;

impl BeforeDiffMetadataHook {
    fn set(hook: impl FnOnce() + 'static) -> Self {
        BEFORE_DIFF_METADATA_HOOK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(hook));
        });
        Self
    }
}

impl Drop for BeforeDiffMetadataHook {
    fn drop(&mut self) {
        BEFORE_DIFF_METADATA_HOOK.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

#[test]
fn service_diff_single_repo_reuses_worktree_registry_check_with_identical_output() {
    let fix = TempGitFixture::new("fw-wt-diff-reuse-single");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = service
        .create("wt_reuse_single", "feat/reuse-single", Some("main"), None)
        .unwrap();
    let wt_path = PathBuf::from(&info.path);
    fs::write(wt_path.join("README.md"), "hello world\nreused registry\n").unwrap();
    fs::write(wt_path.join("untracked.txt"), "new file\n").unwrap();

    let expected = worktree_diff(&wt_path, None).unwrap();

    let counter = WorktreeListCounter::start();
    let actual = service.diff("wt_reuse_single", None).unwrap();
    assert_eq!(
        counter.count(),
        1,
        "single-repo native diff should launch git worktree list once instead of twice"
    );
    assert_eq!(actual.status, expected.status);
    assert_eq!(actual.diff_stat, expected.diff_stat);
    assert_eq!(actual.diff, expected.diff);
    assert_eq!(actual.truncated, expected.truncated);
    assert_eq!(actual.stat_truncated, expected.stat_truncated);
    assert_eq!(actual.status_truncated, expected.status_truncated);
    assert_eq!(actual.max_bytes, expected.max_bytes);
    assert!(actual.status.contains("M README.md"));
    assert!(actual.status.contains("?? untracked.txt"));
    assert!(actual.diff.contains("+reused registry"));
}

#[test]
fn service_diff_multi_repo_avoids_duplicate_registry_launch() {
    let fix = TempGitFixture::new("fw-wt-diff-reuse-multi");
    let repo_b = fix.base.join("repo-b");
    fs::create_dir_all(&repo_b).unwrap();
    run_test_git(&repo_b, &["init", "-b", "main"]);
    run_test_git(&repo_b, &["config", "user.email", "test@example.com"]);
    run_test_git(&repo_b, &["config", "user.name", "Test User"]);
    fs::write(repo_b.join("notes.txt"), "repo b initial\n").unwrap();
    run_test_git(&repo_b, &["add", "notes.txt"]);
    run_test_git(&repo_b, &["commit", "-m", "initial commit"]);

    let service = WorktreeService::with_allowed_repos(
        &fix.worktree_root,
        vec![fix.repo.clone(), repo_b.clone()],
        Some(fix.repo.clone()),
    )
    .unwrap();

    let info_a = service
        .create("wt_repo_a", "feat/repo-a", Some("main"), Some(&fix.repo))
        .unwrap();
    let info_b = service
        .create("wt_repo_b", "feat/repo-b", Some("main"), Some(&repo_b))
        .unwrap();
    let wt_a_path = PathBuf::from(&info_a.path);
    let wt_b_path = PathBuf::from(&info_b.path);
    fs::write(wt_a_path.join("README.md"), "hello world\nrepo a edit\n").unwrap();
    fs::write(wt_b_path.join("notes.txt"), "repo b initial\nrepo b edit\n").unwrap();

    let expected_b = worktree_diff(&wt_b_path, None).unwrap();

    // Worktree in the 2nd allowed repo: 1 probe on repo_a + 1 probe on repo_b = 2 (down from 3).
    let counter_b = WorktreeListCounter::start();
    let actual_b = service.diff("wt_repo_b", None).unwrap();
    assert_eq!(
        counter_b.count(),
        2,
        "multi-repo diff matching 2nd repo should launch git worktree list twice instead of 3 times"
    );
    assert_eq!(actual_b.status, expected_b.status);
    assert_eq!(actual_b.diff_stat, expected_b.diff_stat);
    assert_eq!(actual_b.diff, expected_b.diff);

    // Worktree in the 1st allowed repo: 1 probe on repo_a = 1 (down from 2).
    let counter_a = WorktreeListCounter::start();
    let actual_a = service.diff("wt_repo_a", None).unwrap();
    assert_eq!(
        counter_a.count(),
        1,
        "multi-repo diff matching 1st repo should launch git worktree list once instead of twice"
    );
    assert!(actual_a.diff.contains("+repo a edit"));
}

#[test]
fn service_diff_cache_skips_git_phases_and_refreshes_on_index_change_or_expiry() {
    let fix = TempGitFixture::new("fw-wt-diff-cache");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let id = "wt_cached";
    let info = service
        .create(id, "feat/cached", Some("main"), None)
        .unwrap();
    let target = fs::canonicalize(info.path).unwrap();

    fs::write(target.join("README.md"), "first change\n").unwrap();
    let first = service.diff(id, None).unwrap();
    assert!(first.diff.contains("+first change"));
    BEFORE_DIFF_PHASE_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(|| panic!("cache hit launched Git diff phases")));
    });
    assert_eq!(service.diff(id, None).unwrap(), first);
    BEFORE_DIFF_PHASE_HOOK.with(|slot| slot.borrow_mut().take());

    run_test_git(&target, &["add", "README.md"]);
    let staged = service.diff(id, None).unwrap();
    assert!(staged.status.starts_with("M "));
    assert!(staged.diff.is_empty());

    fs::write(target.join("README.md"), "a second change\n").unwrap();
    service
        .diff_cache
        .lock()
        .unwrap()
        .entries
        .get_mut(&target)
        .unwrap()
        .started -= DIFF_CACHE_TTL;
    let refreshed = service.diff(id, None).unwrap();
    assert!(refreshed.diff.contains("+a second change"));
    assert_eq!(service.diff(id, Some(8)).unwrap().max_bytes, 8);
}

#[test]
fn service_diff_cache_refreshes_on_symbolic_head_move_and_lifecycle_mutations() {
    let fix = TempGitFixture::new("fw-wt-diff-cache-head");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let id = "wt_head";
    let info = service
        .create(id, "feat/head-cache", Some("main"), None)
        .unwrap();
    let target = fs::canonicalize(info.path).unwrap();
    assert!(service.diff(id, None).unwrap().status.is_empty());
    let git_dir = service.diff_cache.lock().unwrap().entries[&target]
        .git_dir
        .clone();
    let before = DiffMetadata::read(&git_dir).unwrap();

    // Move the checked-out branch through its owning repo, leaving HEAD and index intact.
    fs::write(fix.repo.join("README.md"), "new base\n").unwrap();
    run_test_git(&fix.repo, &["add", "README.md"]);
    run_test_git(&fix.repo, &["commit", "-m", "new base"]);
    run_test_git(
        &fix.repo,
        &["update-ref", "refs/heads/feat/head-cache", "HEAD"],
    );
    assert_eq!(DiffMetadata::read(&git_dir).unwrap(), before);
    assert!(service.diff(id, None).unwrap().status.starts_with("M "));

    // Both operations invalidate cached snapshots, including through a service clone.
    let clone = service.clone();
    clone
        .create("wt_other", "feat/other-cache", Some("main"), None)
        .unwrap();
    assert!(service.diff_cache.lock().unwrap().entries.is_empty());
    service.diff(id, None).unwrap();
    clone.remove("wt_other", false).unwrap();
    assert!(service.diff_cache.lock().unwrap().entries.is_empty());
}

#[test]
fn service_diff_rejects_when_registration_disappears_before_metadata_resolution() {
    let fix = TempGitFixture::new("fw-wt-diff-vanish-reg");
    let service = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let info = service
        .create("wt_vanish", "feat/vanish-reg", Some("main"), None)
        .unwrap();
    let wt_path = PathBuf::from(&info.path);
    fs::write(wt_path.join("README.md"), "hello world\nvanishing\n").unwrap();
    assert!(
        service
            .diff("wt_vanish", None)
            .unwrap()
            .diff
            .contains("+vanishing")
    );

    let canonical_repo = fs::canonicalize(&fix.repo).unwrap();
    let canonical_wt = fs::canonicalize(&wt_path).unwrap();
    let wt_meta_dir =
        registered_worktree_metadata(&canonical_repo, &canonical_wt, DEFAULT_GIT_TIMEOUT).unwrap();

    let counter = WorktreeListCounter::start();
    let _hook = BeforeDiffMetadataHook::set(move || {
        fs::remove_dir_all(&wt_meta_dir).unwrap();
    });

    let err = service
        .diff("wt_vanish", None)
        .expect_err("diff must fail closed when worktree registration disappears");
    assert_eq!(counter.count(), 1);
    assert!(
        matches!(err, WorktreeError::NotFound(_)),
        "expected WorktreeError::NotFound when registration disappears, got: {err:?}"
    );
}

fn run_gix_diff_samples(tag: &str, iterations: usize) -> Vec<Duration> {
    let fix = TempGitFixture::new(tag);
    for dir in 0..10 {
        let sub = fix.repo.join(format!("dir_{dir:02}"));
        fs::create_dir_all(&sub).unwrap();
        for file in 0..20 {
            fs::write(
                sub.join(format!("file_{file:02}.txt")),
                format!("dir {dir} file {file}\nline 2\nline 3\n"),
            )
            .unwrap();
        }
    }
    run_test_git(&fix.repo, &["add", "."]);
    run_test_git(&fix.repo, &["commit", "-m", "seed 200 files"]);

    let info = create_worktree(
        &fix.repo,
        &fix.worktree_root,
        "wt_p95",
        "feat/gix-p95",
        "main",
    )
    .unwrap();
    let wt_path = PathBuf::from(&info.path);
    for dir in [0, 2, 4, 6, 8] {
        fs::write(
            wt_path.join(format!("dir_{dir:02}/file_05.txt")),
            format!("dir {dir} file 5\nline 2 edited\nline 3\n"),
        )
        .unwrap();
    }
    fs::write(wt_path.join("untracked_a.txt"), "new a\n").unwrap();
    fs::write(wt_path.join("untracked_b.txt"), "new b\n").unwrap();

    // Warm once outside the timed window.
    let warm = worktree_diff(&wt_path, None).unwrap();
    assert!(warm.diff.contains("+line 2 edited"));

    crate::worktrees::GIT_SPAWNS.with(|n| n.set(0));
    let mut durations = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        let res = worktree_diff(&wt_path, None).unwrap();
        durations.push(started.elapsed());
        assert!(!res.truncated && !res.stat_truncated);
    }
    assert_eq!(
        crate::worktrees::GIT_SPAWNS.with(std::cell::Cell::get),
        0,
        "native gix worktree_diff must spawn 0 git subprocesses"
    );
    durations
}

#[test]
fn native_gix_worktree_diff_zero_spawns() {
    let _ = run_gix_diff_samples("fw-wt-gix-zero-spawns", 25);
}

#[test]
#[ignore = "strict wall-clock p95 latency benchmark; run manually with --ignored"]
fn native_gix_worktree_diff_p95_under_budget() {
    let mut durations = run_gix_diff_samples("fw-wt-gix-p95", 25);
    durations.sort();
    let p95 = durations[23];
    let budget = Duration::from_millis(if cfg!(debug_assertions) { 150 } else { 25 });
    assert!(
        p95 <= budget,
        "expected p95 <= {budget:?}, got {p95:?} (min={:?}, med={:?}, max={:?})",
        durations[0],
        durations[12],
        durations[24]
    );
}
