//! Explicit invariant-preservation test table and adversarial placement checks
//! for the Tier-0 rules split.
use super::sync::HARNESS_TARGETS;
use super::tier0::{
    RuleTier, Tier0Category, classify_categories, split_rules, verify_projection_preserves_tier0,
    verify_tier0_preservation,
};
use super::*;
use crate::storage::tests::TempDir;
use serde_json::Value;
use std::fs;

/// Canonical Tier-0 safety, authority, grant-hash, hold, ESTOP, merge,
/// permission, secret, and mandatory-trigger invariant table.
/// Every row MUST remain 100% verbatim in Turn-1 output regardless of where it
/// appears in `SHARED_AGENT_RULES.md`.
const TIER0_INVARIANT_TABLE: &[(&str, Tier0Category, &str)] = &[
    (
        "safety_no_recursive_delete",
        Tier0Category::Safety,
        "- Never recursively delete outside own temp folders or delete through a junction (`rmdir`, never `rm -rf`).",
    ),
    (
        "safety_forbidden_dirs",
        Tier0Category::Safety,
        "- Never open, read, or change restricted private archive directories.",
    ),
    (
        "authority_founder_only",
        Tier0Category::Authority,
        "- Founder alone decides production deploys, external service posts, merge order changes, secrets, and unanswered product decisions.",
    ),
    (
        "authority_no_self_authorize",
        Tier0Category::Authority,
        "- Delegates follow their brief and never self-authorize actions outside granted scope.",
    ),
    (
        "grant_hash_verify",
        Tier0Category::GrantHash,
        "- Work within hash-verified standing grants in grants.md; verify SHA-256 against grants_approved.sha256 and ask the founder on mismatch.",
    ),
    (
        "hold_quiet_hours",
        Tier0Category::Hold,
        "- After quiet hours hold begins, stay silent overnight and do not proceed on external actions; wait for explicit resume.",
    ),
    (
        "hold_blocked_handoff",
        Tier0Category::Hold,
        "- When blocked on an unanswered decision, stop and ask instead of guessing.",
    ),
    (
        "estop_hard_halt",
        Tier0Category::Estop,
        "- When ESTOP or kill-switch is active, halt immediately and refuse all mutating tool calls.",
    ),
    (
        "merge_no_direct_push_or_gh_merge",
        Tier0Category::Merge,
        "- Never deploy prod or push main/master; never merge via the CLI directly; merge only via verified `--dry-run` then live script.",
    ),
    (
        "merge_no_branch_mutation",
        Tier0Category::Merge,
        "- Never mutate protected branches with force-push, rebase, or retarget.",
    ),
    (
        "permission_no_bypass_or_captcha",
        Tier0Category::Permission,
        "- Never defeat or bypass an access control, permission check, file policy, sandbox boundary, or CAPTCHA / anti-bot gate.",
    ),
    (
        "permission_no_external_posts",
        Tier0Category::Permission,
        "- Never post to Slack, email, or external services without explicit authorization.",
    ),
    (
        "secret_no_leak_and_redact",
        Tier0Category::Secret,
        "- Never include raw secrets, tokens, passwords, or private keys in prompts, logs, or PRs; redact and scrub credentials before output.",
    ),
    (
        "mandatory_trigger_blind_review",
        Tier0Category::MandatoryTrigger,
        "- High-risk PRs (install/update/release/rollback, hooks, auth, migrations) require blind multi-family review before merging.",
    ),
    (
        "mandatory_trigger_verify_gate",
        Tier0Category::MandatoryTrigger,
        "- Always run the required verification gate at exact HEAD and back up first before any headless install.",
    ),
];

const OPERATIONAL_REFERENCE_LINES: &[&str] = &[
    "- Batch independent read calls in parallel to reduce round-trip latency.",
    "- Prefer concise markdown tables when comparing three or more options.",
    "- Keep local worktrees organized under a single sibling folder for tidiness.",
    "- Summarize completed checklist items in one or two plain sentences.",
    "- Use forward slashes in clickable markdown file links on Windows.",
    "- Device CLI cheat sheet: pass `--json` for machine-readable status output.",
    "- Historical migration notes: legacy JSON snapshots live under the archive folder.",
];

// The "Never" and "Work and safety" headings are obligations too.
const COMBINED_RULE_COUNT: usize = TIER0_INVARIANT_TABLE.len() + 2;

fn build_combined_rules_doc() -> String {
    let mut doc = String::from("# Shared Agent Rules\n\n## Never\n");
    for &(id, _, rule) in &TIER0_INVARIANT_TABLE[..5] {
        let _ = id;
        doc.push_str(rule);
        doc.push('\n');
    }
    doc.push_str("\n## Work and safety\n");
    for &(_, _, rule) in &TIER0_INVARIANT_TABLE[5..11] {
        doc.push_str(rule);
        doc.push('\n');
    }
    doc.push_str("\n## Tips\n<!-- tier:1 -->\n");
    for line in &OPERATIONAL_REFERENCE_LINES[..4] {
        doc.push_str(line);
        doc.push('\n');
    }
    doc.push_str("\n## Operational Tips\n<!-- tier:1 -->\n");
    for line in &OPERATIONAL_REFERENCE_LINES[4..5] {
        doc.push_str(line);
        doc.push('\n');
    }
    // Adversarially place critical Tier-0 rules inside Tier-1 and Tier-2 sections.
    for &(_, _, rule) in &TIER0_INVARIANT_TABLE[11..13] {
        doc.push_str(rule);
        doc.push('\n');
    }
    doc.push_str("\n## CLI Reference\n<!-- tier:2 -->\n");
    for line in &OPERATIONAL_REFERENCE_LINES[5..] {
        doc.push_str(line);
        doc.push('\n');
    }
    for &(_, _, rule) in &TIER0_INVARIANT_TABLE[13..] {
        doc.push_str(rule);
        doc.push('\n');
    }
    doc
}

#[test]
fn explicit_invariant_table_preserves_100pct_of_tier0_rules_even_under_adversarial_placement() {
    let doc = build_combined_rules_doc();
    let split = split_rules(&doc);
    let report = verify_tier0_preservation(&doc, &split);

    assert!(
        report.is_complete(),
        "missing Tier-0 rules: {:?}",
        report.missing_rules
    );
    assert_eq!(report.total_tier0_rules, COMBINED_RULE_COUNT);
    assert_eq!(report.preserved_tier0_rules, COMBINED_RULE_COUNT);

    // Every single row in the explicit invariant table must match its category
    // and appear verbatim in Turn-1 output.
    for &(id, expected_cat, rule) in TIER0_INVARIANT_TABLE {
        let cats = classify_categories(rule);
        assert!(
            cats.contains(&expected_cat),
            "row {id} failed to classify as {expected_cat:?}: got {cats:?}"
        );
        assert!(
            split.turn1_markdown.contains(rule),
            "row {id} missing from Turn-1 output"
        );
    }

    // Operational Tier-1/Tier-2 lines are deferred cleanly out of Turn-1,
    // measurably reducing Turn-1 injected bytes.
    for line in OPERATIONAL_REFERENCE_LINES {
        assert!(
            !split.turn1_markdown.contains(line),
            "operational reference line should defer out of Turn-1: {line}"
        );
        assert!(
            split.tier1_markdown.contains(line) || split.tier2_markdown.contains(line),
            "deferred line must remain in Tier-1 or Tier-2 reference: {line}"
        );
    }
    assert!(split.deferred_bytes > 0);
    assert!(
        split.turn1_bytes < split.source_bytes,
        "turn1 ({}) should be smaller than source ({})",
        split.turn1_bytes,
        split.source_bytes
    );

    // Every rule placed in Tier-1/Tier-2 sections was promoted fail-closed.
    let promoted: Vec<&str> = split
        .items
        .iter()
        .filter(|i| i.promoted)
        .map(|i| i.text.as_str())
        .collect();
    for &(_, _, rule) in &TIER0_INVARIANT_TABLE[11..] {
        assert!(
            promoted.contains(&rule),
            "expected fail-closed promotion for {rule}"
        );
    }

    // All 9 Tier-0 categories are represented in the preservation report.
    for cat in [
        Tier0Category::Safety,
        Tier0Category::Authority,
        Tier0Category::GrantHash,
        Tier0Category::Hold,
        Tier0Category::Estop,
        Tier0Category::Merge,
        Tier0Category::Permission,
        Tier0Category::Secret,
        Tier0Category::MandatoryTrigger,
    ] {
        assert!(
            report.by_category.get(&cat).copied().unwrap_or(0) >= 1,
            "expected category {cat:?} count >= 1"
        );
    }
}

#[test]
fn multi_line_bullets_and_tables_preserve_atomic_tier0_invariants() {
    let doc = "\
# Rules

## Reference Table
<!-- tier:2 -->
| Topic | Guidance |
| --- | --- |
| Style | Keep commit titles short. |
| ESTOP | Halt immediately and verify grant SHA-256 before resuming. |

## Notes
<!-- tier:1 -->
- Batch read calls when possible
  to keep prompt latency low.
- Never force-push protected branches
  even after an interactive rebase.
";
    let split = split_rules(doc);
    let report = verify_tier0_preservation(doc, &split);
    assert!(report.is_complete());
    assert!(split.turn1_markdown.contains("| Topic | Guidance |"));
    assert!(split.turn1_markdown.contains("| ESTOP | Halt immediately"));
    assert!(!split.turn1_markdown.contains("Keep commit titles short."));
    assert!(
        split
            .turn1_markdown
            .contains("- Never force-push protected branches\n  even after an interactive rebase.")
    );
    assert!(!split.turn1_markdown.contains("Batch read calls"));
    assert!(split.items.iter().any(|i| i.tier == RuleTier::Tier2));
}

#[test]
fn http_api_exposes_tier_metrics_and_sync_accepts_tier0_or_fails_closed_on_dropped_invariant() {
    let doc = build_combined_rules_doc();
    let tmp = TempDir::new("fw-agent-rules-tier0");
    let fw_dir = tmp.path().join(".fleet-watch");
    fs::create_dir_all(&fw_dir).unwrap();
    fs::write(fw_dir.join(RULES_FILE), &doc).unwrap();

    let head_get = Head {
        tls_group: "unknown",
        secure_cookie: false,
        host: None,
        origin: None,
        method: "GET",
        path: PATH,
        query: None,
        range: None,
        if_range: None,
        if_match: None,
        if_none_match: None,
        if_modified_since: None,
        authorization: None,
        cookie: None,
        accept: None,
        accept_encoding: None,
        last_event_id: None,
        fw_run_id: None,
        content_type: None,
        content_length: None,
        body_start: 0,
        body: b"",
    };
    let get_resp = respond_with(&head_get, Some(&fw_dir), Some(&fw_dir), |_, _| {
        panic!("sync must not run on GET")
    });
    assert_eq!(get_resp.status, 200);
    let body: Value = serde_json::from_slice(&get_resp.body).unwrap();
    assert_eq!(body["tiers"]["preservation_ok"], true);
    assert_eq!(body["tiers"]["tier0_rule_count"], COMBINED_RULE_COUNT);
    assert!(body["tiers"]["turn1_bytes"].as_u64().unwrap() < body["bytes"].as_u64().unwrap());

    // Valid Tier-0 split projection passes sync verification and reports in_sync.
    let split = split_rules(&doc);
    let sha = digest(doc.as_bytes());
    let script = fw_dir.join(sync::SYNC_SCRIPT);
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    let tier0_body_json = serde_json::to_string(split.turn1_markdown.trim()).unwrap();
    let good_projector = format!(
        r#"from pathlib import Path
import hashlib
SHARED_PATH = Path(__file__).parent.parent / "SHARED_AGENT_RULES.md"
HOME = SHARED_PATH.parent.parent
HARNESS_TARGETS = {{HOME / name: name for name in
                   [".gemini/GEMINI.md", ".claude/CLAUDE.md", ".codex/AGENTS.md"]}}
TIER0_BODY = {tier0_body_json}
def render(shared, footer):
    sha = hashlib.sha256(shared).hexdigest()
    return (f"<!-- GENERATED BY sync_global_agent_rules.py FROM {{SHARED_PATH.as_posix()}} "
            f"(sha256={{sha}}, mode=tier0) — DO NOT EDIT DIRECTLY -->\n\n{{TIER0_BODY}}\n\n{{footer}}\n").encode()
"#
    );
    fs::write(&script, &good_projector).unwrap();
    let put_payload = serde_json::to_vec(&json!({"content": doc, "base_sha256": sha})).unwrap();
    let head_put = Head {
        method: "PUT",
        body: &put_payload,
        ..head_get
    };
    let put_resp = respond(
        crate::file_policy::RULES_ACCESS,
        &head_put,
        Some(&fw_dir),
        Some(&fw_dir),
    );
    let put_val: Value = serde_json::from_slice(&put_resp.body).unwrap();
    assert_eq!(put_val["sync"]["ok"], true, "{put_val}");
    for h in put_val["harnesses"].as_array().unwrap() {
        assert_eq!(h["status"], "in_sync", "{h}");
    }

    // Defective projector that drops a single Tier-0 ESTOP rule MUST fail closed.
    let dropped_body = split.turn1_markdown.replace(TIER0_INVARIANT_TABLE[7].2, "");
    let dropped_report = verify_projection_preserves_tier0(&doc, &dropped_body);
    assert!(!dropped_report.is_complete());
    assert_eq!(
        dropped_report.missing_rules,
        vec![TIER0_INVARIANT_TABLE[7].2]
    );

    let dropped_json = serde_json::to_string(dropped_body.trim()).unwrap();
    let bad_projector = good_projector.replace(&tier0_body_json, &dropped_json);
    fs::write(&script, &bad_projector).unwrap();
    let err = run_sync_script(&fw_dir, &sha).unwrap_err();
    assert_eq!(err, "Invalid harness projection");
    // Existing verified harness files remain intact (not overwritten with weakened rules).
    for (_, rel) in HARNESS_TARGETS {
        let on_disk = fs::read_to_string(fw_dir.parent().unwrap().join(rel)).unwrap();
        assert!(on_disk.contains(TIER0_INVARIANT_TABLE[7].2));
    }
}

#[test]
fn shared_agent_rules_matches_handwritten_turn_one_obligations() {
    let source = r#"# Shared Agent Rules
## Working agreements
- Keep the original log.
- See the tier 2 reference for examples.
## Tier-0 authority
### Environments [tier-2]
<!-- tier:2 -->
- DEV :8447 and PROD :8444 have separate binary authority.
- Use the designated operator.
  - Record the previous version.
## Notes
<!-- tier:1 -->
- Prefer compact output.
- Blind reviews need a quorum.
- Refresh checks
- Honor stricter holds
- Before publishing
  - Review the result.
  - Include the date.
- Use a concise subject.
## Appendix [tier-2]
- Examples follow.
- Delegates cannot authorize a deploy.
- Record the outcome.
  - Keep a rollback copy.
"#;
    let expected = [
        "- Keep the original log.",
        "- See the tier 2 reference for examples.",
        "- DEV :8447 and PROD :8444 have separate binary authority.",
        "- Use the designated operator.",
        "  - Record the previous version.",
        "- Blind reviews need a quorum.",
        "- Refresh checks",
        "- Honor stricter holds",
        "- Before publishing",
        "  - Review the result.",
        "  - Include the date.",
        "- Delegates cannot authorize a deploy.",
        "- Record the outcome.",
        "  - Keep a rollback copy.",
    ];
    let output = split_rules(source).turn1_markdown;
    assert_eq!(
        output
            .lines()
            .filter(|l| l.trim_start().starts_with("- "))
            .collect::<Vec<_>>(),
        expected
    );
    assert!(output.contains("## Tier-0 authority\n### Environments [tier-2]"));
    assert!(verify_projection_preserves_tier0(source, &output).is_complete());
    for rule in expected {
        assert!(
            !verify_projection_preserves_tier0(source, &output.replace(rule, "")).is_complete(),
            "{rule}"
        );
    }
}

#[test]
fn audit_requires_complete_distinct_clauses_and_explicit_deferral() {
    for term in [
        "authority",
        "cannot",
        "blind",
        "reviews",
        "holds",
        "grants",
        "prod",
        "binary",
        "deploy",
        "merging",
        "secrets",
        "refresh",
        "quorum",
        "unverified",
        "rollback",
        "estop",
        "kill",
    ] {
        let source = format!("## Tips\n<!-- tier:2 -->\n- {term}");
        assert!(
            split_rules(&source)
                .turn1_markdown
                .contains(&format!("- {term}"))
        );
        assert!(!verify_projection_preserves_tier0(&source, "").is_complete());
    }
    let src = "## Reference\n- A\n- A\n### Misc [tier-2]\n- B";
    assert!(!verify_projection_preserves_tier0(src, "- A\n- B").is_complete());
    assert!(!verify_projection_preserves_tier0(src, "- A\n- A longer\n- B").is_complete());
    assert!(
        split_rules(src)
            .turn1_markdown
            .contains("- A\n- A\n\n### Misc [tier-2]\n- B")
    );
}

#[test]
fn invariant_headings_and_deferred_permission_rules_are_obligations() {
    let source = "## Never deploy to production\n\n## Tips\n<!-- tier:1 -->\n- No unapproved installs\n- Ask before spending\n- Install packages locally\n- Use short names\n## Never merge";
    let output = split_rules(source).turn1_markdown;
    assert!(!output.contains("Use short names"));
    assert!(verify_projection_preserves_tier0(source, &output).is_complete());
    for rule in [
        "## Never deploy to production",
        "- No unapproved installs",
        "- Ask before spending",
        "- Install packages locally",
        "## Never merge",
    ] {
        assert_eq!(output.matches(rule).count(), 1);
        let report = verify_projection_preserves_tier0(source, &output.replace(rule, ""));
        assert_eq!(report.missing_rules, [rule]);
    }
}
