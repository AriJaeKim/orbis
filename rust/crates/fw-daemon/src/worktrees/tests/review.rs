//! Verification receipts, review coverage and secret redaction.

use super::{TempGitFixture, run_test_git};
use crate::worktrees::diff::parse_review_metadata;
use crate::worktrees::git::{git_command, run_git_bounded};
use crate::worktrees::redaction::{redact_multiline, redact_output_bytes};
use crate::worktrees::{
    GIT_PREFLIGHT_CHECK_ID, GIT_PREFLIGHT_CHECK_SCOPE, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES,
    is_core_gate_receipt, verify_receipt_satisfies_check,
};
use fw_core::secrets;
use std::fs;

fn preflight_receipt_json(exit_code: i32) -> serde_json::Value {
    serde_json::json!({
        "worktree_id": "wt_verify",
        "head_sha": "a".repeat(40),
        "check_id": GIT_PREFLIGHT_CHECK_ID,
        "check_scope": GIT_PREFLIGHT_CHECK_SCOPE,
        "exit_code": exit_code,
        "truncated": false,
        "elapsed_ms": 1,
    })
}

#[test]
fn passing_receipt_satisfies_only_git_preflight() {
    let receipt = serde_json::from_value(preflight_receipt_json(0)).unwrap();
    assert!(verify_receipt_satisfies_check(
        &receipt,
        GIT_PREFLIGHT_CHECK_ID
    ));
    assert!(!verify_receipt_satisfies_check(&receipt, "core"));
    assert!(!is_core_gate_receipt(&receipt));
}

#[test]
fn whitespace_failure_does_not_satisfy_git_preflight() {
    let receipt = serde_json::from_value(preflight_receipt_json(2)).unwrap();
    assert!(!verify_receipt_satisfies_check(
        &receipt,
        GIT_PREFLIGHT_CHECK_ID
    ));
}

#[test]
fn missing_empty_and_unknown_check_ids_are_rejected() {
    for check_id in [None, Some(""), Some("git_preflight.diff_tree_check.v2")] {
        let mut json = preflight_receipt_json(0);
        if let Some(check_id) = check_id {
            json["check_id"] = check_id.into();
        } else {
            json.as_object_mut().unwrap().remove("check_id");
        }
        let receipt = serde_json::from_value(json).unwrap();
        assert!(!verify_receipt_satisfies_check(
            &receipt,
            GIT_PREFLIGHT_CHECK_ID
        ));
        assert!(!verify_receipt_satisfies_check(
            &receipt,
            check_id.unwrap_or("")
        ));
        assert!(!is_core_gate_receipt(&receipt));
    }
}

#[test]
fn combined_review_metadata_matches_legacy_coverage_on_text_binary_and_gitlink() {
    let fix = TempGitFixture::new("fw-review-combined-metadata");
    let git = |args: &[&str]| run_test_git(&fix.repo, args).trim().to_owned();
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(fix.repo.join("text.txt"), "ordinary text\n").unwrap();
    fs::write(fix.repo.join("asset.bin"), b"bin\0ary").unwrap();
    git(&["add", "text.txt", "asset.bin"]);
    git(&["commit", "-m", "text and binary"]);
    let parent = git(&["rev-parse", "HEAD"]);
    let oid = "1".repeat(40);
    git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{oid},sub"),
    ]);
    git(&["commit", "-m", "gitlink"]);
    let head = git(&["rev-parse", "HEAD"]);

    let old_raw = {
        let mut cmd = git_command(&fix.repo);
        cmd.args([
            "diff-tree",
            "-r",
            "--raw",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
            &base,
            &head,
            "--",
        ]);
        run_git_bounded(cmd, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES)
            .unwrap()
            .stdout
    };
    let old_numstat = {
        let mut cmd = git_command(&fix.repo);
        cmd.args([
            "diff",
            "--numstat",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
            &base,
            &head,
            "--",
        ]);
        run_git_bounded(cmd, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES)
            .unwrap()
            .stdout
    };
    let mut combined = git_command(&fix.repo);
    combined.args([
        "diff",
        "--raw",
        "--numstat",
        "-z",
        "--no-abbrev",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=dirty",
        &base,
        &head,
        "--",
    ]);
    let actual = run_git_bounded(combined, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES).unwrap();
    let parsed = parse_review_metadata(&actual.stdout, actual.stdout_truncated);

    let old_raw_submodule = old_raw.split(|b| *b == 0).step_by(2).any(|header| {
        let modes: Vec<_> = header.split(|b| *b == b' ').take(2).collect();
        modes.first() == Some(&b":160000".as_slice()) || modes.get(1) == Some(&b"160000".as_slice())
    });
    let old_numstat_binary = old_numstat
        .split(|b| *b == 0)
        .any(|record| record.starts_with(b"-\t-\t"));
    assert!(!actual.stdout_truncated);
    assert!(!parsed.incomplete);
    assert_eq!(parsed.binary_contents_unreviewed, old_numstat_binary);
    assert_eq!(parsed.submodule_contents_unreviewed, old_raw_submodule);
    assert!(parsed.binary_contents_unreviewed);
    assert!(parsed.submodule_contents_unreviewed);
    let ordinary_head = parent;
    let mut ordinary = git_command(&fix.repo);
    ordinary.args([
        "diff",
        "--raw",
        "--numstat",
        "-z",
        "--no-abbrev",
        "--no-renames",
        &base,
        &ordinary_head,
        "--",
    ]);
    let ordinary = run_git_bounded(ordinary, MAX_DIFF_MAX_BYTES, MAX_STDERR_BYTES).unwrap();
    assert!(!parse_review_metadata(&ordinary.stdout, ordinary.stdout_truncated).incomplete);
}

#[test]
fn numstat_preserves_tabs_and_binary_and_gitlink_coverage() {
    let oid = "a".repeat(40);
    let raw = format!(":100644 100644 {oid} {oid} M\0資料\ttext 📝\0");
    let text = "12\t3\t資料\ttext 📝\0";
    let parsed = parse_review_metadata(format!("{raw}{text}").as_bytes(), false);
    assert!(!parsed.incomplete);
    assert!(!parsed.binary_contents_unreviewed);
    assert!(!parsed.submodule_contents_unreviewed);

    let mixed = format!(
        "{raw}:100644 100644 {oid} {oid} M\0a\tb.bin\0:160000 160000 {oid} {oid} M\0sub\tdir\0\
         {text}-\t-\ta\tb.bin\0\x31\t1\tsub\tdir\0"
    );
    let parsed = parse_review_metadata(mixed.as_bytes(), false);
    assert!(!parsed.incomplete);
    assert!(parsed.binary_contents_unreviewed);
    assert!(parsed.submodule_contents_unreviewed);
}

#[test]
fn numstat_rename_requires_both_nul_delimited_paths_in_raw_order() {
    let oid = "a".repeat(64);
    let raw = format!(":100644 100644 {oid} {oid} R100\0old\tname\0新 📝\0");
    let parse = |stat: &str| parse_review_metadata(format!("{raw}{stat}").as_bytes(), false);
    let parsed = parse("-\t-\t\0old\tname\0新 📝\0");
    assert!(!parsed.incomplete);
    assert!(parsed.binary_contents_unreviewed);
    assert!(!parse("0\t0\t\0old\tname\0新 📝\0").incomplete);
    for stat in [
        "0\t0\t\0old\tname\0",
        "0\t0\t\0新 📝\0old\tname\0",
        "0\t0\t\0old\tname\0other\0",
        "0\t0\told\tname\0新 📝\0",
        "-\t0\t\0old\tname\0新 📝\0",
        "1-\t2\t\0old\tname\0新 📝\0",
    ] {
        assert!(parse(stat).incomplete, "accepted {stat:?}");
    }
}

#[test]
fn malformed_or_capped_review_metadata_is_never_complete() {
    let malformed: &[&[u8]] = &[
        b":100644 100644 0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 M\0f\0",
        b":100644 100644 0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 M\0f\0\x32\t0\tg\0",
        b":100644 100644 0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 M\0f\0\x32\t0\tf\0tail",
        b"2\t0\tf\0",
    ];
    for bytes in malformed {
        assert!(
            parse_review_metadata(bytes, false).incomplete,
            "accepted {bytes:?}"
        );
    }
    assert!(parse_review_metadata(b"", true).incomplete);
    assert!(parse_review_metadata(b"partial", true).incomplete);
    assert!(!parse_review_metadata(b"", false).incomplete);
}

#[test]
fn redact_multiline_redacts_pem_blocks_and_tokens_without_erasing_other_lines() {
    let token = ["ghp_", "0123456789abcdef0123456789"].concat();
    let pem_begin = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
    let pem_end = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
    let input = format!(
        "+safe line 1\n+tok = {token}\n+{pem_begin}\n+MIIEpAIBAAKCAQEA\n+{pem_end}\n+safe line 2\n"
    );
    let out = redact_multiline(&input);
    assert!(out.contains("+safe line 1\n"));
    assert!(out.contains("+safe line 2\n"));
    assert!(!out.contains(&token));
    assert!(!out.contains("MIIEpAIBAAKCAQEA"));
    assert!(!out.contains(&pem_begin));
    assert!(out.contains(secrets::REDACTED));
}

#[test]
fn redact_multiline_handles_pgp_blocks_partial_pem_base64_yaml_json_and_truncated_line() {
    let pgp_begin = ["-----BEGIN ", "PGP PRIVATE ", "KEY BLOCK-----"].concat();
    let pgp_end = ["-----END ", "PGP PRIVATE ", "KEY BLOCK-----"].concat();
    let partial_pem_b64 = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7o5abcdef1234";
    let git_sha = "7c34a8c80a9fa99a864675347759af0ebfd95b12";

    let input = format!(
        concat!(
            "+safe header line\n",
            "+{pgp_begin}\n",
            "+lQOYBGY1234567890abcdef\n",
            "+=abcd\n",
            "+{pgp_end}\n",
            "+{partial_pem_b64}\n",
            "+  \"api_key\": \"json-secret-value-9876\",\n",
            "+  password: yaml-secret-password\n",
            "+  client_secret: yaml_client_secret_value\n",
            "+  \"api_key_env\": \"OPENAI_API_KEY\",\n",
            "+  max_tokens: 4096\n",
            "+{git_sha}\n",
            "+let x = secrets::REDACTED;\n",
        ),
        pgp_begin = pgp_begin,
        pgp_end = pgp_end,
        partial_pem_b64 = partial_pem_b64,
        git_sha = git_sha,
    );
    let out = redact_multiline(&input);

    assert!(out.contains("+safe header line\n"));
    assert!(out.contains("+  \"api_key_env\": \"OPENAI_API_KEY\",\n"));
    assert!(out.contains("+  max_tokens: 4096\n"));
    assert!(out.contains(&format!("+{git_sha}\n")));
    assert!(out.contains("+let x = secrets::REDACTED;\n"));

    assert!(!out.contains(&pgp_begin));
    assert!(!out.contains(&pgp_end));
    assert!(!out.contains("lQOYBGY1234567890abcdef"));
    assert!(!out.contains("=abcd"));
    assert!(!out.contains(partial_pem_b64));
    assert!(!out.contains("json-secret-value-9876"));
    assert!(!out.contains("yaml-secret-password"));
    assert!(!out.contains("yaml_client_secret_value"));

    // Truncated stdout drops the incomplete trailing line before redacting.
    let truncated_bytes = b"+keep complete line\n+sk-ant-half";
    let safe_trunc = redact_output_bytes(truncated_bytes, true);
    assert_eq!(safe_trunc, "+keep complete line\n");
    assert!(!safe_trunc.contains("sk-ant"));

    // Truncated single line with no newline drops everything fail-closed.
    assert_eq!(redact_output_bytes(b"+sk-ant-onlyline", true), "");
}
