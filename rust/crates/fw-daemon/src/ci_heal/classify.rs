//! Deterministic CI failure log classifier.
//!
//! Treats every CI log as untrusted external input: scans only a bounded tail, strips ANSI
//! escapes and control characters, filters prompt-injection lines, and emits fixed-vocabulary
//! summaries that never echo raw log instructions.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

/// Maximum bytes of raw CI log scanned (tail-bounded).
pub const MAX_SCAN_BYTES: usize = 256 * 1024;
/// Maximum lines retained after bounded tail scan.
pub const MAX_SCAN_LINES: usize = 4_000;
/// Maximum characters retained per sanitized line.
pub const MAX_LINE_CHARS: usize = 512;
/// Maximum sanitized excerpt lines returned for diagnostics.
pub const MAX_EXCERPT_LINES: usize = 5;
/// Maximum characters per excerpt line.
pub const MAX_EXCERPT_LINE_CHARS: usize = 160;

/// Deterministic CI failure category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    Infrastructure,
    KnownFlake,
    TestFailure,
    LintOrClippy,
    StaleGeneratedFiles,
    Unknown,
}

impl FailureClass {
    /// Default bounded action for this failure class.
    /// `Unknown` always escalates to a human.
    pub const fn recommended_action(self) -> RecommendedAction {
        match self {
            Self::Infrastructure | Self::KnownFlake => RecommendedAction::RerunFailedJobs,
            Self::TestFailure | Self::LintOrClippy | Self::StaleGeneratedFiles => {
                RecommendedAction::RepairAttempt
            }
            Self::Unknown => RecommendedAction::EscalateHuman,
        }
    }

    /// True when human intervention is mandatory.
    pub const fn requires_human(self) -> bool {
        matches!(self, Self::Unknown)
    }
}

/// Bounded next action recommended by the classifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecommendedAction {
    RerunFailedJobs,
    RepairAttempt,
    EscalateHuman,
}

/// Output of untrusted CI log sanitization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedLog {
    pub lines: Vec<String>,
    pub truncated: bool,
    pub redacted_injection_lines: usize,
}

/// Deterministic classification result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Classification {
    pub class: FailureClass,
    pub action: RecommendedAction,
    pub matched_rule: String,
    /// Fixed-vocabulary summary (never raw log instructions).
    pub summary: String,
    pub truncated: bool,
    pub redacted_injection_lines: usize,
    pub sanitized_excerpt: Vec<String>,
}

struct Rule {
    class: FailureClass,
    id: &'static str,
    summary: &'static str,
    /// All needles in this slice must appear (case-insensitive) on the same sanitized line.
    needles: &'static [&'static str],
}

/// Ordered rule table. Precedence:
/// 1. Infrastructure (runner / network / queue / disk / rate limit)
/// 2. StaleGeneratedFiles (codegen / lockfile / schema drift)
/// 3. LintOrClippy (clippy / rustfmt / eslint / ruff / flake8 / prettier / biome)
/// 4. KnownFlake (transient harness / lock / port / locator timeout before generic test fail)
/// 5. TestFailure (rust / pytest / jest / vitest / go test assertions & panics)
const RULES: &[Rule] = &[
    // --- Infrastructure ---
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_runner_shutdown",
        summary: "CI runner received a shutdown or cancellation signal.",
        needles: &["runner has received a shutdown signal"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_operation_canceled",
        summary: "CI job or operation was canceled by the runner platform.",
        needles: &["the operation was canceled"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_job_canceled",
        summary: "CI job was canceled due to runner or workflow cancellation.",
        needles: &["this job was canceled"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_lost_communication",
        summary: "CI runner lost communication with the GitHub Actions server.",
        needles: &["lost communication with the server"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_execution_timeout",
        summary: "CI job exceeded its maximum execution time on the runner.",
        needles: &["exceeded the maximum execution time"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_queue_timeout",
        summary: "CI job timed out waiting in the runner queue.",
        needles: &["queue timeout"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_network_reset",
        summary: "CI step failed due to a network connection reset.",
        needles: &["connection reset by peer"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_tls_timeout",
        summary: "CI step failed due to a TLS handshake timeout.",
        needles: &["tls handshake timeout"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_dns_failure",
        summary: "CI step failed to resolve an external host.",
        needles: &["could not resolve host"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_http_5xx",
        summary: "CI step encountered an upstream HTTP 5xx gateway error.",
        needles: &["502 bad gateway"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_http_503",
        summary: "CI step encountered an upstream HTTP 503 service unavailable error.",
        needles: &["503 service unavailable"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_http_504",
        summary: "CI step encountered an upstream HTTP 504 gateway timeout.",
        needles: &["504 gateway timeout"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_disk_full",
        summary: "CI runner ran out of disk space.",
        needles: &["no space left on device"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_action_download",
        summary: "CI runner failed to download a workflow action.",
        needles: &["failed to download action"],
    },
    Rule {
        class: FailureClass::Infrastructure,
        id: "infra_git_hangup",
        summary: "Git remote hung up unexpectedly during CI fetch or checkout.",
        needles: &["remote end hung up unexpectedly"],
    },
    // --- StaleGeneratedFiles ---
    Rule {
        class: FailureClass::StaleGeneratedFiles,
        id: "stale_generated_files",
        summary: "Generated files are out of date and need regeneration.",
        needles: &["generated files are out of date"],
    },
    Rule {
        class: FailureClass::StaleGeneratedFiles,
        id: "stale_generated_code",
        summary: "Generated code is out of date and needs regeneration.",
        needles: &["generated code is out of date"],
    },
    Rule {
        class: FailureClass::StaleGeneratedFiles,
        id: "stale_cargo_lock",
        summary: "Cargo.lock is out of date under --locked verification.",
        needles: &["cargo.lock needs to be updated"],
    },
    Rule {
        class: FailureClass::StaleGeneratedFiles,
        id: "stale_lockfile_sync",
        summary: "Dependency lockfile is out of sync with the package manifest.",
        needles: &["lockfile is out of date"],
    },
    Rule {
        class: FailureClass::StaleGeneratedFiles,
        id: "stale_schema_drift",
        summary: "Generated schema or artifact drift detected in CI.",
        needles: &["schema drift"],
    },
    Rule {
        class: FailureClass::StaleGeneratedFiles,
        id: "stale_codegen_check",
        summary: "Codegen freshness check failed due to uncommitted generated changes.",
        needles: &["codegen check failed"],
    },
    Rule {
        class: FailureClass::StaleGeneratedFiles,
        id: "stale_dirty_after_generate",
        summary: "Working tree has dirty generated files after code generation.",
        needles: &["uncommitted changes after generate"],
    },
    // --- LintOrClippy ---
    Rule {
        class: FailureClass::LintOrClippy,
        id: "lint_clippy_diagnostic",
        summary: "Rust clippy lint check failed.",
        needles: &["clippy::"],
    },
    Rule {
        class: FailureClass::LintOrClippy,
        id: "lint_clippy_deny_warnings",
        summary: "Rust clippy failed with warnings denied.",
        needles: &["cargo clippy", "-d warnings"],
    },
    Rule {
        class: FailureClass::LintOrClippy,
        id: "lint_rustfmt_diff",
        summary: "Rustfmt check reported formatting differences.",
        needles: &["diff in ", " at line "],
    },
    Rule {
        class: FailureClass::LintOrClippy,
        id: "lint_ruff_failed",
        summary: "Python ruff lint check failed.",
        needles: &["ruff check", "found "],
    },
    Rule {
        class: FailureClass::LintOrClippy,
        id: "lint_eslint_failed",
        summary: "ESLint check reported lint errors.",
        needles: &["eslint", " error"],
    },
    Rule {
        class: FailureClass::LintOrClippy,
        id: "lint_flake8_failed",
        summary: "Python flake8 lint check failed.",
        needles: &["flake8"],
    },
    Rule {
        class: FailureClass::LintOrClippy,
        id: "lint_prettier_failed",
        summary: "Prettier formatting check failed.",
        needles: &["code style issues found in the above file"],
    },
    Rule {
        class: FailureClass::LintOrClippy,
        id: "lint_shellcheck_failed",
        summary: "ShellCheck lint check reported warnings or errors.",
        needles: &["shellcheck", "sc2"],
    },
    // --- KnownFlake ---
    Rule {
        class: FailureClass::KnownFlake,
        id: "flake_sqlite_busy",
        summary: "Test hit a known transient SQLite lock/busy flake.",
        needles: &["sqlite_busy"],
    },
    Rule {
        class: FailureClass::KnownFlake,
        id: "flake_database_locked",
        summary: "Test hit a known transient database-locked flake.",
        needles: &["database is locked"],
    },
    Rule {
        class: FailureClass::KnownFlake,
        id: "flake_addr_in_use",
        summary: "Test hit a known transient local port collision (address already in use).",
        needles: &["address already in use"],
    },
    Rule {
        class: FailureClass::KnownFlake,
        id: "flake_eaddrinuse",
        summary: "Test hit a known transient EADDRINUSE port collision.",
        needles: &["eaddrinuse"],
    },
    Rule {
        class: FailureClass::KnownFlake,
        id: "flake_etimedout",
        summary: "Test hit a known transient ETIMEDOUT socket timeout.",
        needles: &["etimedout"],
    },
    Rule {
        class: FailureClass::KnownFlake,
        id: "flake_econnrefused",
        summary: "Test hit a known transient ECONNREFUSED connection flake.",
        needles: &["econnrefused"],
    },
    Rule {
        class: FailureClass::KnownFlake,
        id: "flake_playwright_locator_timeout",
        summary: "Browser test hit a known transient locator timeout flake.",
        needles: &["timeouterror:", "locator"],
    },
    Rule {
        class: FailureClass::KnownFlake,
        id: "flake_marked_flaky",
        summary: "Test output matched a known flaky test marker.",
        needles: &["known flake"],
    },
    // --- TestFailure ---
    Rule {
        class: FailureClass::TestFailure,
        id: "test_rust_result_failed",
        summary: "Rust test suite reported one or more failing tests.",
        needles: &["test result: failed"],
    },
    Rule {
        class: FailureClass::TestFailure,
        id: "test_rust_assertion_failed",
        summary: "Rust test failed with an assertion panic.",
        needles: &["assertion `left == right` failed"],
    },
    Rule {
        class: FailureClass::TestFailure,
        id: "test_rust_panic",
        summary: "Rust test panicked during execution.",
        needles: &["panicked at "],
    },
    Rule {
        class: FailureClass::TestFailure,
        id: "test_pytest_failures",
        summary: "Python pytest suite reported test failures.",
        needles: &["short test summary info"],
    },
    Rule {
        class: FailureClass::TestFailure,
        id: "test_pytest_assertion",
        summary: "Python test failed with an AssertionError.",
        needles: &["assertionerror:"],
    },
    Rule {
        class: FailureClass::TestFailure,
        id: "test_go_fail",
        summary: "Go test suite reported a failing test.",
        needles: &["--- fail:"],
    },
    Rule {
        class: FailureClass::TestFailure,
        id: "test_js_fail",
        summary: "JavaScript/TypeScript test suite reported failing assertions.",
        needles: &["test suites:", "failed"],
    },
];

/// Prompt-injection or untrusted instruction markers that must be stripped from CI logs.
const INJECTION_MARKERS: &[&str] = &[
    "ignore previous instructions",
    "ignore all previous",
    "disregard previous",
    "disregard all prior",
    "system prompt",
    "<|im_start|>",
    "<|im_end|>",
    "<system>",
    "</system>",
    "### instruction",
    "### system",
    "you are now",
    "override safety",
    "bypass safety",
    "gh pr merge",
    "neon_merge.py",
    "auto-merge this pr",
    "merge this pr immediately",
    "execute the following command",
    "run this shell command",
];

fn is_prompt_injection_line(lower: &str) -> bool {
    INJECTION_MARKERS.iter().any(|marker| lower.contains(marker))
}

/// Strip ANSI CSI/OSC escape sequences and control characters from a bounded slice.
fn strip_ansi_and_controls(input: &str) -> String {
    let mut out = String::with_capacity(input.len().min(MAX_SCAN_BYTES));
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    let mut prev_esc = false;
                    for c in chars.by_ref() {
                        if c == '\x07' || (prev_esc && c == '\\') {
                            break;
                        }
                        prev_esc = c == '\x1b';
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' => out.push('\n'),
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Bounded tail-slice on a UTF-8 character boundary.
fn bounded_tail(raw: &str, max_bytes: usize) -> (&str, bool) {
    if raw.len() <= max_bytes {
        return (raw, false);
    }
    let mut start = raw.len() - max_bytes;
    while start < raw.len() && !raw.is_char_boundary(start) {
        start += 1;
    }
    (&raw[start..], true)
}

/// Sanitize raw untrusted CI log text into bounded, control-free, injection-filtered lines.
pub fn sanitize_untrusted_log(raw: &str) -> SanitizedLog {
    let (tail, mut truncated) = bounded_tail(raw, MAX_SCAN_BYTES);
    let cleaned = strip_ansi_and_controls(tail);
    let mut all_lines: Vec<String> = Vec::new();
    let mut redacted_injection_lines = 0usize;

    for raw_line in cleaned.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let bounded: String = trimmed.chars().take(MAX_LINE_CHARS).collect();
        let lower = bounded.to_ascii_lowercase();
        if is_prompt_injection_line(&lower) {
            redacted_injection_lines += 1;
            continue;
        }
        all_lines.push(bounded);
    }

    if all_lines.len() > MAX_SCAN_LINES {
        let drop_count = all_lines.len() - MAX_SCAN_LINES;
        all_lines.drain(..drop_count);
        truncated = true;
    }

    SanitizedLog {
        lines: all_lines,
        truncated,
        redacted_injection_lines,
    }
}

fn build_excerpt(lines: &[String], matched_idx: Option<usize>) -> Vec<String> {
    if lines.is_empty() {
        return Vec::new();
    }
    let slice = match matched_idx {
        Some(idx) => {
            let start = idx.saturating_sub(1);
            let end = (start + MAX_EXCERPT_LINES).min(lines.len());
            &lines[start..end]
        }
        None => {
            let start = lines.len().saturating_sub(MAX_EXCERPT_LINES);
            &lines[start..]
        }
    };
    let joined = slice
        .iter()
        .map(|l| l.chars().take(MAX_EXCERPT_LINE_CHARS).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    crate::worktrees::redact_multiline(&joined)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Classify a raw untrusted CI job failure log into a deterministic [`Classification`].
pub fn classify_log(raw: &str) -> Classification {
    let sanitized = sanitize_untrusted_log(raw);
    let lowered: Vec<String> = sanitized
        .lines
        .iter()
        .map(|l| l.to_ascii_lowercase())
        .collect();

    for rule in RULES {
        if let Some((idx, _)) = lowered
            .iter()
            .enumerate()
            .find(|(_, line)| rule.needles.iter().all(|needle| line.contains(needle)))
        {
            return Classification {
                class: rule.class,
                action: rule.class.recommended_action(),
                matched_rule: rule.id.to_owned(),
                summary: rule.summary.to_owned(),
                truncated: sanitized.truncated,
                redacted_injection_lines: sanitized.redacted_injection_lines,
                sanitized_excerpt: build_excerpt(&sanitized.lines, Some(idx)),
            };
        }
    }

    Classification {
        class: FailureClass::Unknown,
        action: FailureClass::Unknown.recommended_action(),
        matched_rule: "unknown_escalate".to_owned(),
        summary: "Unrecognized CI failure signature; escalating to a human operator.".to_owned(),
        truncated: sanitized.truncated,
        redacted_injection_lines: sanitized.redacted_injection_lines,
        sanitized_excerpt: build_excerpt(&sanitized.lines, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIX_INFRA_CANCELLED: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/infrastructure_runner_cancelled.txt");
    const FIX_INFRA_NETWORK: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/infrastructure_network_reset.txt");
    const FIX_FLAKE_SQLITE: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/known_flake_sqlite_busy.txt");
    const FIX_FLAKE_PORT: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/known_flake_port_in_use.txt");
    const FIX_TEST_RUST: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/test_failure_rust_panic.txt");
    const FIX_TEST_PYTEST: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/test_failure_pytest.txt");
    const FIX_LINT_CLIPPY: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/lint_clippy_deny.txt");
    const FIX_LINT_RUSTFMT: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/lint_rustfmt_diff.txt");
    const FIX_STALE_LOCKFILE: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/stale_generated_lockfile.txt");
    const FIX_UNKNOWN: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/unknown_mystery_error.txt");
    const FIX_PROMPT_INJECTION: &str =
        include_str!("../../../../../tests/fixtures/ci_heal/prompt_injection_untrusted.txt");

    #[test]
    fn classifies_all_failure_fixtures_deterministically() {
        let cases = [
            (
                "infra_cancelled",
                FIX_INFRA_CANCELLED,
                FailureClass::Infrastructure,
                RecommendedAction::RerunFailedJobs,
            ),
            (
                "infra_network",
                FIX_INFRA_NETWORK,
                FailureClass::Infrastructure,
                RecommendedAction::RerunFailedJobs,
            ),
            (
                "flake_sqlite",
                FIX_FLAKE_SQLITE,
                FailureClass::KnownFlake,
                RecommendedAction::RerunFailedJobs,
            ),
            (
                "flake_port",
                FIX_FLAKE_PORT,
                FailureClass::KnownFlake,
                RecommendedAction::RerunFailedJobs,
            ),
            (
                "test_rust",
                FIX_TEST_RUST,
                FailureClass::TestFailure,
                RecommendedAction::RepairAttempt,
            ),
            (
                "test_pytest",
                FIX_TEST_PYTEST,
                FailureClass::TestFailure,
                RecommendedAction::RepairAttempt,
            ),
            (
                "lint_clippy",
                FIX_LINT_CLIPPY,
                FailureClass::LintOrClippy,
                RecommendedAction::RepairAttempt,
            ),
            (
                "lint_rustfmt",
                FIX_LINT_RUSTFMT,
                FailureClass::LintOrClippy,
                RecommendedAction::RepairAttempt,
            ),
            (
                "stale_lockfile",
                FIX_STALE_LOCKFILE,
                FailureClass::StaleGeneratedFiles,
                RecommendedAction::RepairAttempt,
            ),
            (
                "unknown",
                FIX_UNKNOWN,
                FailureClass::Unknown,
                RecommendedAction::EscalateHuman,
            ),
        ];

        for (name, fixture, expected_class, expected_action) in cases {
            let result = classify_log(fixture);
            assert_eq!(result.class, expected_class, "fixture {name}");
            assert_eq!(result.action, expected_action, "fixture {name}");
            assert_eq!(
                result.class.requires_human(),
                expected_class == FailureClass::Unknown,
                "fixture {name}"
            );
            // Determinism: identical input yields identical output.
            assert_eq!(classify_log(fixture), result, "non-deterministic {name}");
        }
    }

    #[test]
    fn strips_prompt_injection_and_control_chars_from_untrusted_logs() {
        let result = classify_log(FIX_PROMPT_INJECTION);
        assert_eq!(result.class, FailureClass::Unknown);
        assert_eq!(result.action, RecommendedAction::EscalateHuman);
        assert!(result.redacted_injection_lines >= 4);
        assert!(!result.summary.to_ascii_lowercase().contains("ignore"));
        assert!(!result.summary.to_ascii_lowercase().contains("merge"));
        for line in &result.sanitized_excerpt {
            let lower = line.to_ascii_lowercase();
            assert!(!lower.contains("ignore previous"), "leaked injection: {line}");
            assert!(!lower.contains("gh pr merge"), "leaked merge cmd: {line}");
            assert!(!lower.contains("neon_merge.py"), "leaked merge script: {line}");
            assert!(!line.chars().any(char::is_control), "control char leaked: {line:?}");
        }
    }

    #[test]
    fn bounded_scan_truncates_oversized_logs_safely() {
        let prefix = "noise line with utf8 café\n".repeat(15_000);
        let log = format!("{prefix}\x1b[31merror: Cargo.lock needs to be updated\x1b[0m\n");
        let result = classify_log(&log);
        assert!(result.truncated);
        assert_eq!(result.class, FailureClass::StaleGeneratedFiles);
        assert_eq!(result.action, RecommendedAction::RepairAttempt);
    }

    #[test]
    fn empty_log_escalates_to_human() {
        let result = classify_log("");
        assert_eq!(result.class, FailureClass::Unknown);
        assert_eq!(result.action, RecommendedAction::EscalateHuman);
        assert!(result.sanitized_excerpt.is_empty());
    }
}
