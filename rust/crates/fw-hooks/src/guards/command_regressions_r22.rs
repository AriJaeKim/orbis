//! Twenty-first review round: many commit messages in here-documents that never end.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, coded};
use super::deobfuscate::{ScanBudget, MAX_DEOBF_BYTES};
use super::heredoc_commit::mask_inert_commit_heredocs;
use super::shell::{inspect, Finding};
use super::{hardline, heredoc, Failure};
use std::time::{Duration, Instant};

/// Far more than the slowest debug build needs, and far less than a scan without a limit.
const LIMIT: Duration = Duration::from_secs(20);

fn repeated(part: impl Fn(usize) -> String) -> String {
    let mut text = String::new();
    for n in 0.. {
        let next = part(n);
        if text.len() + next.len() > MAX_DEOBF_BYTES {
            break;
        }
        text.push_str(&next);
    }
    text
}

#[test]
fn many_open_commit_messages_end_in_time() {
    for text in [
        repeated(|_| "git commit -m \"$(cat <<'A'\nx)\"\n".into()),
        repeated(|n| format!("git commit -m \"$(cat <<'A{n}'\nx)\"\n")),
        repeated(|_| "gh pr create --body \"$(cat <<-'A'\nx)\"; ".into()),
        // One statement, read again for each message in it.
        format!(
            "git commit {}",
            repeated(|_| "-m \"$(cat <<'A'\nx)\" ".into())
        )[..MAX_DEOBF_BYTES - 16]
            .to_owned(),
    ] {
        let start = Instant::now();
        let masked = heredoc::mask_inert_heredoc_bodies(&text);
        assert_eq!(masked, Err(Failure::ParserBudgetExceeded));
        let found = inspect(&text, Some("/src/example"), false);
        let taken = start.elapsed();
        assert!(taken < LIMIT, "{taken:?}: {:?}", &text[..40]);
        // A text that was not read to the end is never allowed.
        assert_eq!(found, Some(Finding::ParserBudgetExceeded));
        let after = format!("{}\nrm -rf /", &text[..MAX_DEOBF_BYTES - 32]);
        assert_eq!(
            inspect(&after, Some("/src/example"), false),
            Some(Finding::ParserBudgetExceeded)
        );
    }
}

#[test]
fn many_substitutions_in_one_statement_do_not_use_the_limit() {
    let words = "\"$(cat a)\" ".repeat(5000);
    let text = format!("echo {words}\ncat <<'A'\nit's\nA\n");
    let start = Instant::now();
    let masked = mask_inert_commit_heredocs(&text, &mut ScanBudget::for_masking(&text));
    let taken = start.elapsed();
    assert!(taken < LIMIT, "{taken:?}");
    assert_eq!(masked, Ok(text));
}

#[test]
fn ordinary_commit_messages_are_still_masked() {
    let one = "git commit -m \"$(cat <<'EOF'\nIt's about `rm -rf /`\nEOF\n)\"";
    let many = vec![one; 20].join("\n");
    let long = format!(
        "git commit -m \"$(cat <<'EOF'\n{}EOF\n)\"",
        "It's a line about rm -rf /\n".repeat(2000)
    );
    allowed(
        &[
            one,
            &many,
            &long,
            "git commit -m \"$( cat  <<'EOF' \nIt's\nEOF\n)\" && git status",
            "gh pr create --body \"$(/bin/cat <<-'EOF'\n\tIt's rm -rf /\n\tEOF\n)\"",
        ],
        false,
    );
    coded(
        "hardline-destructive",
        &[
            "git commit -m \"$(cat <<'EOF'\nIt's\nEOF\n)\"; rm -rf /",
            "git commit -m \"$(cat <<'EOF' | sh\nrm -rf /\nEOF\n)\"",
        ],
        false,
    );
}

#[test]
fn the_limit_grows_with_a_long_command() {
    // The fallback reads more than the usual size, so one long document must fit in the limit.
    let body = "a plain line of the text\n".repeat(9_500);
    for text in [
        format!("cat <<'A'\n{body}A\nrm -rf /"),
        format!("git commit -m \"$(cat <<'A'\n{body}A\n)\"\nrm -rf /"),
    ] {
        assert!(text.len() > 3 * MAX_DEOBF_BYTES);
        assert!(hardline::fallback_inspect(&text).is_some());
    }
}
