use super::*;

#[test]
fn anchor_validation_accepts_tracked_and_rejects_traversal_and_hallucinations() {
    let tree = TrackedRepoTree::from_git_ls_tree(
        "100644 blob abc123\tsrc/lib.rs\n040000 tree def456\tsrc\n100644 blob 789\ttests/smoke.rs\n",
    )
    .with_line_counts([("src/lib.rs", 120)]);
    assert!(tree.contains("src/lib.rs") && !tree.contains("src"));
    let ok = validate_anchor(
        &DiagnosticAnchor { path: "src/lib.rs".into(), line: Some(12), column: Some(4) },
        &tree,
    );
    assert_eq!(ok.unwrap().path, "src/lib.rs");
    for (bad_path, line, col, expected) in [
        ("../src/lib.rs", Some(1), None, AnchorValidationError::PathTraversal),
        ("/etc/passwd", Some(1), None, AnchorValidationError::AbsolutePath),
        ("C:/src/lib.rs", Some(1), None, AnchorValidationError::DrivePrefix),
        ("src\\lib.rs", Some(1), None, AnchorValidationError::BackslashSeparator),
        (
            "src/missing.rs",
            Some(1),
            None,
            AnchorValidationError::UntrackedOrHallucinatedPath { path: "src/missing.rs".into() },
        ),
        ("src/lib.rs", Some(0), None, AnchorValidationError::InvalidLineZero),
        ("src/lib.rs", Some(1), Some(0), AnchorValidationError::InvalidColumnZero),
        (
            "src/lib.rs",
            Some(121),
            None,
            AnchorValidationError::LineOutOfBounds {
                path: "src/lib.rs".into(),
                line: 121,
                max_lines: 120,
            },
        ),
    ] {
        let err = validate_anchor(
            &DiagnosticAnchor { path: bad_path.into(), line, column: col },
            &tree,
        )
        .unwrap_err();
        assert_eq!(err, expected, "{bad_path}");
    }
    assert_eq!(
        TrackedRepoTree::from_git_repo(Path::new("."), "--exec=evil").unwrap_err(),
        AnchorValidationError::InvalidGitRevision
    );
}

#[test]
fn ltl3_moore_monitor_halts_on_a_b_a_oscillation_and_identical_replay() {
    let mut osc = OscillationMonitor::new();
    assert_eq!(osc.record_failed_state("aaa").unwrap(), Ltl3Verdict::Inconclusive);
    assert_eq!(osc.record_failed_state("bbb").unwrap(), Ltl3Verdict::Inconclusive);
    assert_eq!(osc.record_failed_state("aaa").unwrap(), Ltl3Verdict::False);
    assert_eq!(osc.state(), MonitorState::Oscillating);
    assert!(osc.is_halted());
    assert_eq!(osc.record_resolved_state("ccc").unwrap(), Ltl3Verdict::False);

    let persisted = OscillationMonitor::from_persisted(&["aaa".into(), "bbb".into()], true).unwrap();
    assert!(persisted.is_halted());
    assert_eq!(persisted.verdict(), Ltl3Verdict::False);

    let mut replay = OscillationMonitor::new();
    assert_eq!(replay.record_failed_state("aaa").unwrap(), Ltl3Verdict::Inconclusive);
    assert_eq!(replay.record_failed_state("AAA").unwrap(), Ltl3Verdict::False);
    assert_eq!(replay.state(), MonitorState::IdenticalReplay);
}

#[test]
fn mr1_catches_undeclared_deletions_pure_renames_modes_binaries_and_quoted_paths() {
    let tree = TrackedRepoTree::from_tracked_paths([
        "src/auth.rs",
        "src/legacy.rs",
        "src/old_name.rs",
        "src/space file.rs",
        "src/secret \"q\".rs",
        "scripts/run.sh",
        "assets/logo.png",
    ]);
    let anchor = DiagnosticAnchor { path: "src/auth.rs".into(), line: Some(1), column: None };
    let check = |changed: &[&str], diff: &str, anchors: &[DiagnosticAnchor]| {
        verify_metamorphic_repair(&MetamorphicCheckInput {
            changed_paths: changed,
            unified_diff: diff,
            anchors,
            tracked_tree: &tree,
            prior_failed_state_hashes: &[],
            max_changed_files: DEFAULT_MAX_REPAIR_FILES,
            max_diff_lines: DEFAULT_MAX_REPAIR_DIFF_LINES,
            baseline_failing_tests: &["auth::smoke"],
            post_repair_failing_tests: &[],
        })
    };

    // 1. Undeclared file deletion (both `diff --git` + `deleted file mode` and plain `---` / `+++ /dev/null`).
    let git_del = "diff --git a/src/auth.rs b/src/auth.rs\n\
                   --- a/src/auth.rs\n\
                   +++ b/src/auth.rs\n\
                   @@ -1 +1 @@\n\
                   -let ok = false;\n\
                   +let ok = true;\n\
                   diff --git a/src/legacy.rs b/src/legacy.rs\n\
                   deleted file mode 100644\n\
                   --- a/src/legacy.rs\n\
                   +++ /dev/null\n\
                   @@ -1 +0,0 @@\n\
                   -pub fn legacy() {}\n";
    let rep_del = check(&["src/auth.rs"], git_del, std::slice::from_ref(&anchor));
    assert!(!rep_del.mr1_passed);
    assert!(rep_del.violations.contains(&MetamorphicViolation::Mr1UndeclaredDiffPath {
        path: "src/legacy.rs".into(),
    }));

    let plain_del = "--- a/src/legacy.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-pub fn legacy() {}\n";
    let rep_plain_del = check(&["src/auth.rs"], plain_del, std::slice::from_ref(&anchor));
    assert!(rep_plain_del.violations.contains(&MetamorphicViolation::Mr1UndeclaredDiffPath {
        path: "src/legacy.rs".into(),
    }));

    // 2. Pure rename (no `---` / `+++` headers): both `rename from` and `rename to` must be declared.
    let pure_rename = "diff --git a/src/old_name.rs b/src/auth.rs\n\
                       similarity index 100%\n\
                       rename from src/old_name.rs\n\
                       rename to src/auth.rs\n";
    let rep_ren_from = check(&["src/auth.rs"], pure_rename, std::slice::from_ref(&anchor));
    assert!(rep_ren_from.violations.contains(&MetamorphicViolation::Mr1UndeclaredDiffPath {
        path: "src/old_name.rs".into(),
    }));
    let rep_ren_to = check(&["src/old_name.rs"], pure_rename, std::slice::from_ref(&anchor));
    assert!(rep_ren_to.violations.contains(&MetamorphicViolation::Mr1UndeclaredDiffPath {
        path: "src/auth.rs".into(),
    }));
    assert!(check(&["src/old_name.rs", "src/auth.rs"], pure_rename, std::slice::from_ref(&anchor)).passed());

    // 3. Mode-only change and binary diff (no `---` / `+++` lines).
    let mode_diff = "diff --git a/scripts/run.sh b/scripts/run.sh\nold mode 100644\nnew mode 100755\n";
    let rep_mode = check(&["src/auth.rs"], mode_diff, std::slice::from_ref(&anchor));
    assert!(rep_mode.violations.contains(&MetamorphicViolation::Mr1UndeclaredDiffPath {
        path: "scripts/run.sh".into(),
    }));

    let bin_diff = "diff --git a/assets/logo.png b/assets/logo.png\n\
                    index 1111111..2222222 100644\n\
                    Binary files a/assets/logo.png and b/assets/logo.png differ\n";
    let rep_bin = check(&["src/auth.rs"], bin_diff, std::slice::from_ref(&anchor));
    assert!(rep_bin.violations.contains(&MetamorphicViolation::Mr1UndeclaredDiffPath {
        path: "assets/logo.png".into(),
    }));

    // 4. Quoted paths with spaces, escaped quotes, and octal escapes.
    let quoted_undeclared = "diff --git \"a/src/space file.rs\" \"b/src/\\163ecret \\\"q\\\".rs\"\n\
                             similarity index 90%\n\
                             rename from \"src/space file.rs\"\n\
                             rename to \"src/\\163ecret \\\"q\\\".rs\"\n\
                             --- \"a/src/space file.rs\"\n\
                             +++ \"b/src/\\163ecret \\\"q\\\".rs\"\n\
                             @@ -1 +1 @@\n\
                             -let a = 1;\n\
                             +let a = 2;\n";
    let space_anchor = DiagnosticAnchor { path: "src/space file.rs".into(), line: Some(1), column: None };
    let rep_quoted_bad = check(&["src/space file.rs"], quoted_undeclared, std::slice::from_ref(&space_anchor));
    assert!(rep_quoted_bad.violations.contains(&MetamorphicViolation::Mr1UndeclaredDiffPath {
        path: "src/secret \"q\".rs".into(),
    }));
    let rep_quoted_ok = check(
        &["src/space file.rs", "src/secret \"q\".rs"],
        quoted_undeclared,
        std::slice::from_ref(&space_anchor),
    );
    assert!(rep_quoted_ok.passed(), "{:?}", rep_quoted_ok.violations);
}

#[test]
fn mr1_counts_double_minus_and_double_plus_lines_inside_hunks_without_spoofing_headers() {
    let tree = TrackedRepoTree::from_tracked_paths(["src/query.rs"]);
    let anchor = DiagnosticAnchor { path: "src/query.rs".into(), line: Some(1), column: None };
    let hunk_with_dashes_and_pluses = "diff --git a/src/query.rs b/src/query.rs\n\
                                       --- a/src/query.rs\n\
                                       +++ b/src/query.rs\n\
                                       @@ -1,2 +1,2 @@\n\
                                       --- old sql comment\n\
                                       -let x = 1;\n\
                                       +++ b/src/undeclared_spoof.rs\n\
                                       +let x = 2;\n";
    assert_eq!(count_diff_body_lines(hunk_with_dashes_and_pluses), 4);
    assert_eq!(extract_declared_diff_paths(hunk_with_dashes_and_pluses), vec!["src/query.rs"]);

    let capped = verify_metamorphic_repair(&MetamorphicCheckInput {
        changed_paths: &["src/query.rs"],
        unified_diff: hunk_with_dashes_and_pluses,
        anchors: &[anchor],
        tracked_tree: &tree,
        prior_failed_state_hashes: &[],
        max_changed_files: DEFAULT_MAX_REPAIR_FILES,
        max_diff_lines: 3,
        baseline_failing_tests: &["query::smoke"],
        post_repair_failing_tests: &[],
    });
    assert!(!capped.mr1_passed);
    assert!(capped.violations.contains(&MetamorphicViolation::Mr1DiffTooLarge {
        lines: 4,
        max_lines: 3,
    }));
    assert!(
        !capped
            .violations
            .iter()
            .any(|v| matches!(v, MetamorphicViolation::Mr1UndeclaredDiffPath { .. }))
    );
}

#[test]
fn post_repair_state_hash_detects_base_a_b_a_across_advancing_heads_in_git_and_diff_fallback() {
    use crate::merge_train::test_repo::{TempDir, run_git};

    // 1. Diff-only fallback: `base -> A` vs `B -> A` with different `index` headers,
    //    shifted `@@` line offsets, and different removed pre-image lines (`x = 0` vs `x = 2`).
    let diff_base_to_a = "diff --git a/src/auth.rs b/src/auth.rs\n\
                          index 0000001..aaaaaaa 100644\n\
                          --- a/src/auth.rs\n\
                          +++ b/src/auth.rs\n\
                          @@ -10,3 +10,3 @@\n\
                           fn check() {\n\
                          -    let x = 0;\n\
                          +    let x = 1;\n\
                           }\n";
    let diff_a_to_b = "diff --git a/src/auth.rs b/src/auth.rs\n\
                       index aaaaaaa..bbbbbbb 100644\n\
                       --- a/src/auth.rs\n\
                       +++ b/src/auth.rs\n\
                       @@ -10,3 +10,3 @@\n\
                        fn check() {\n\
                       -    let x = 1;\n\
                       +    let x = 2;\n\
                        }\n";
    let diff_b_to_a = "diff --git a/src/auth.rs b/src/auth.rs\n\
                       index bbbbbbb..aaaaaaa 100644\n\
                       --- a/src/auth.rs\n\
                       +++ b/src/auth.rs\n\
                       @@ -42,3 +42,3 @@\n\
                        fn check() {\n\
                       -    let x = 2;\n\
                       +    let x = 1;\n\
                        }\n";
    let h_a1 = state_hash_from_diff(diff_base_to_a);
    let h_b = state_hash_from_diff(diff_a_to_b);
    let h_a2 = state_hash_from_diff(diff_b_to_a);
    assert_ne!(h_a1, h_b);
    assert_eq!(h_a1, h_a2, "normalized post-hunk fallback must match base->A and B->A");

    // 2. Real git repo across advancing commits `base -> A -> B -> A` touching TWO different files.
    let repo = TempDir::new().unwrap();
    run_git(repo.path(), &["init", "-b", "dev"]);
    std::fs::create_dir_all(repo.path().join("src")).unwrap();
    std::fs::write(repo.path().join("src/auth.rs"), "pub fn auth() -> i32 {\n    0\n}\n").unwrap();
    std::fs::write(repo.path().join("src/helper.rs"), "pub fn help() -> i32 {\n    10\n}\n").unwrap();
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "base"]);
    let sha_base = run_git(repo.path(), &["rev-parse", "HEAD"]);

    // Commit A: modifies src/auth.rs (`0` -> `1`).
    std::fs::write(repo.path().join("src/auth.rs"), "pub fn auth() -> i32 {\n    1\n}\n").unwrap();
    let patch_base_to_a = format!("{}\n", run_git(repo.path(), &["diff"]));
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "attempt A"]);
    let sha_a = run_git(repo.path(), &["rev-parse", "HEAD"]);

    // Commit B: modifies src/helper.rs (`10` -> `20`), keeping src/auth.rs at `1`.
    std::fs::write(repo.path().join("src/helper.rs"), "pub fn help() -> i32 {\n    20\n}\n").unwrap();
    let patch_a_to_b = format!("{}\n", run_git(repo.path(), &["diff"]));
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "attempt B"]);
    let sha_b = run_git(repo.path(), &["rev-parse", "HEAD"]);

    // Candidate 3 on top of B: reverts src/helper.rs (`20` -> `10`), returning repo tree to state A!
    std::fs::write(repo.path().join("src/helper.rs"), "pub fn help() -> i32 {\n    10\n}\n").unwrap();
    let patch_b_to_a = format!("{}\n", run_git(repo.path(), &["diff"]));

    let tree_base = TrackedRepoTree::from_git_repo(repo.path(), &sha_base).unwrap();
    let tree_a = TrackedRepoTree::from_git_repo(repo.path(), &sha_a).unwrap();
    let tree_b = TrackedRepoTree::from_git_repo(repo.path(), &sha_b).unwrap();

    let state_a_from_base = post_repair_state_hash(&patch_base_to_a, Some(&tree_base));
    let state_b_from_a = post_repair_state_hash(&patch_a_to_b, Some(&tree_a));
    let state_a_from_b = post_repair_state_hash(&patch_b_to_a, Some(&tree_b));
    assert_ne!(state_a_from_base, state_b_from_a);
    assert_eq!(state_a_from_base, state_a_from_b, "projected git tree state A must match across commits");

    let anchor_helper = DiagnosticAnchor { path: "src/helper.rs".into(), line: Some(2), column: None };
    let history = vec![state_a_from_base, state_b_from_a];
    let report = verify_metamorphic_repair(&MetamorphicCheckInput {
        changed_paths: &["src/helper.rs"],
        unified_diff: &patch_b_to_a,
        anchors: &[anchor_helper],
        tracked_tree: &tree_b,
        prior_failed_state_hashes: &history,
        max_changed_files: DEFAULT_MAX_REPAIR_FILES,
        max_diff_lines: DEFAULT_MAX_REPAIR_DIFF_LINES,
        baseline_failing_tests: &["auth::suite"],
        post_repair_failing_tests: &[],
    });
    assert!(!report.mr2_passed);
    assert_eq!(report.ltl3_verdict, Ltl3Verdict::False);
    assert!(
        report
            .violations
            .iter()
            .any(|v| matches!(v, MetamorphicViolation::Mr2StateOscillation { .. }))
    );
}

#[test]
fn diff_state_preserves_no_eof_newline_crlf_and_ignores_forged_full_index_oid() {
    use crate::merge_train::test_repo::{TempDir, run_git};
    let run_git_raw = |dir: &Path, args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };

    let repo = TempDir::new().unwrap();
    run_git(repo.path(), &["init", "-b", "dev"]);
    run_git(repo.path(), &["config", "core.autocrlf", "false"]);
    std::fs::create_dir_all(repo.path().join("src")).unwrap();

    // 1. No-trailing-newline file: `base` -> `A` (still no trailing newline) -> `B` (adds newline) -> `A` (strips newline).
    std::fs::write(repo.path().join("src/no_nl.rs"), b"pub fn v() -> i32 { 0 }").unwrap();
    // 2. CRLF file: `base` -> `A` -> `B` -> `A`, preserving `\r\n` bytes for exact git blob SHA-1 OIDs!
    std::fs::write(
        repo.path().join("src/crlf.rs"),
        b"pub fn crlf() -> i32 {\r\n    10\r\n}\r\n",
    )
    .unwrap();
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "base"]);
    let sha_base = run_git(repo.path(), &["rev-parse", "HEAD"]);

    // State A: edit both no-trailing-newline and CRLF files.
    std::fs::write(repo.path().join("src/no_nl.rs"), b"pub fn v() -> i32 { 1 }").unwrap();
    std::fs::write(
        repo.path().join("src/crlf.rs"),
        b"pub fn crlf() -> i32 {\r\n    20\r\n}\r\n",
    )
    .unwrap();
    let patch_base_to_a = run_git_raw(repo.path(), &["diff"]);
    assert!(
        patch_base_to_a.contains("\\ No newline at end of file"),
        "expected no-newline marker in patch: {patch_base_to_a}"
    );
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "A"]);
    let sha_a = run_git(repo.path(), &["rev-parse", "HEAD"]);

    // State B: add a trailing newline to `no_nl.rs` and advance `crlf.rs` to 30.
    std::fs::write(repo.path().join("src/no_nl.rs"), b"pub fn v() -> i32 { 1 }\n").unwrap();
    std::fs::write(
        repo.path().join("src/crlf.rs"),
        b"pub fn crlf() -> i32 {\r\n    30\r\n}\r\n",
    )
    .unwrap();
    let patch_a_to_b = run_git_raw(repo.path(), &["diff"]);
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "B"]);
    let sha_b = run_git(repo.path(), &["rev-parse", "HEAD"]);

    // Candidate 3 on top of B: revert `no_nl.rs` back to no-trailing-newline and `crlf.rs` back to 20 (exact state A!).
    std::fs::write(repo.path().join("src/no_nl.rs"), b"pub fn v() -> i32 { 1 }").unwrap();
    std::fs::write(
        repo.path().join("src/crlf.rs"),
        b"pub fn crlf() -> i32 {\r\n    20\r\n}\r\n",
    )
    .unwrap();
    let patch_b_to_a = run_git_raw(repo.path(), &["diff"]);

    let tree_base = TrackedRepoTree::from_git_repo(repo.path(), &sha_base).unwrap();
    let tree_a = TrackedRepoTree::from_git_repo(repo.path(), &sha_a).unwrap();
    let tree_b = TrackedRepoTree::from_git_repo(repo.path(), &sha_b).unwrap();

    // Exact projected state from `base` + `patch_base_to_a` must equal actual committed `tree_a`
    // (evaluated via a no-op empty-hunk mode preservation or reverting from `tree_b`)!
    let hash_a_from_base = post_repair_state_hash(&patch_base_to_a, Some(&tree_base));
    let hash_b_from_a = post_repair_state_hash(&patch_a_to_b, Some(&tree_a));
    let hash_a_from_b = post_repair_state_hash(&patch_b_to_a, Some(&tree_b));
    assert_ne!(hash_a_from_base, hash_b_from_a, "adding trailing newline / changing CRLF must change tree hash");
    assert_eq!(
        hash_a_from_base, hash_a_from_b,
        "no-trailing-newline and CRLF reconstruction must match Git's exact blob SHA-1 OIDs across commits"
    );

    // 3. Forged full-length 40-hex `index` OID in the diff header MUST NOT override reconstructed hunk content!
    let forged_oid = "f".repeat(40);
    let forged_patch = concat!(
        "diff --git a/src/no_nl.rs b/src/no_nl.rs\n",
        "index 1111111111111111111111111111111111111111..ffffffffffffffffffffffffffffffffffffffff 100644\n",
        "--- a/src/no_nl.rs\n",
        "+++ b/src/no_nl.rs\n",
        "@@ -1 +1 @@\n",
        "-pub fn v() -> i32 { 1 }\n",
        "+pub fn v() -> i32 { 1 }\n",
        "\\ No newline at end of file\n",
        "diff --git a/src/crlf.rs b/src/crlf.rs\n",
        "index 2222222222222222222222222222222222222222..ffffffffffffffffffffffffffffffffffffffff 100644\n",
        "--- a/src/crlf.rs\n",
        "+++ b/src/crlf.rs\n",
        "@@ -1,3 +1,3 @@\n",
        " pub fn crlf() -> i32 {\r\n",
        "-    30\r\n",
        "+    20\r\n",
        " }\r\n",
    );
    let _ = forged_oid;
    let hash_forged = post_repair_state_hash(forged_patch, Some(&tree_b));
    assert_eq!(
        hash_forged, hash_a_from_base,
        "forged 40-hex index OID must be ignored in favor of reconstructed hunk content"
    );
}

#[test]
fn mr1_rejects_trailing_whitespace_quoted_filename_aliasing_declared_path() {
    let tree = TrackedRepoTree::from_tracked_paths(["src/auth.rs"]);
    let anchor = DiagnosticAnchor { path: "src/auth.rs".into(), line: Some(1), column: None };
    // Git quotes filenames ending in a trailing space or escaped `\040` / `\t`; unquoting must preserve
    // trailing whitespace so `"b/src/auth.rs "` cannot alias declared `"src/auth.rs"`!
    for quoted_path in ["\"b/src/auth.rs \"", "\"b/src/auth.rs\\040\"", "\"b/src/auth.rs\\t\""] {
        let diff = format!(
            "diff --git \"a/src/auth.rs\" {quoted_path}\n\
             --- \"a/src/auth.rs\"\n\
             +++ {quoted_path}\n\
             @@ -1 +1 @@\n\
             -let ok = false;\n\
             +let ok = true;\n"
        );
        let report = verify_metamorphic_repair(&MetamorphicCheckInput {
            changed_paths: &["src/auth.rs"],
            unified_diff: &diff,
            anchors: std::slice::from_ref(&anchor),
            tracked_tree: &tree,
            prior_failed_state_hashes: &[],
            max_changed_files: DEFAULT_MAX_REPAIR_FILES,
            max_diff_lines: DEFAULT_MAX_REPAIR_DIFF_LINES,
            baseline_failing_tests: &["auth::smoke"],
            post_repair_failing_tests: &[],
        });
        assert!(!report.mr1_passed, "trailing-whitespace filename {quoted_path} must not alias src/auth.rs");
        assert!(
            report
                .violations
                .iter()
                .any(|v| matches!(v, MetamorphicViolation::Mr1UndeclaredDiffPath { .. })),
            "expected Mr1UndeclaredDiffPath for {quoted_path}, got {:?}",
            report.violations
        );
    }
}

#[test]
fn mr3_requires_anchor_overlap_with_actual_diff_touched_paths_not_just_declared_paths() {
    let tree = TrackedRepoTree::from_tracked_paths(["src/auth/login.rs", "src/billing/invoice.rs"]);
    let anchor = DiagnosticAnchor {
        path: "src/auth/login.rs".into(),
        line: Some(1),
        column: None,
    };
    // Caller declares BOTH the anchored file (`src/auth/login.rs`) and an unrelated file
    // (`src/billing/invoice.rs`), while the actual unified diff ONLY edits `src/billing/invoice.rs`!
    let diff_only_billing = "diff --git a/src/billing/invoice.rs b/src/billing/invoice.rs\n\
                             --- a/src/billing/invoice.rs\n\
                             +++ b/src/billing/invoice.rs\n\
                             @@ -1 +1 @@\n\
                             -let total = 0;\n\
                             +let total = 1;\n";
    let report = verify_metamorphic_repair(&MetamorphicCheckInput {
        changed_paths: &["src/auth/login.rs", "src/billing/invoice.rs"],
        unified_diff: diff_only_billing,
        anchors: &[anchor],
        tracked_tree: &tree,
        prior_failed_state_hashes: &[],
        max_changed_files: DEFAULT_MAX_REPAIR_FILES,
        max_diff_lines: DEFAULT_MAX_REPAIR_DIFF_LINES,
        baseline_failing_tests: &["auth::login"],
        post_repair_failing_tests: &[],
    });
    assert!(report.mr1_passed, "MR1 passes when diff paths are a subset of declared changed_paths");
    assert!(
        !report.mr3_passed,
        "MR3 must reject declaring an untouched anchor file while editing an unrelated file"
    );
    assert!(report.violations.contains(&MetamorphicViolation::Mr3AnchorMismatch {
        changed_paths: vec!["src/billing/invoice.rs".into()],
    }));
}
