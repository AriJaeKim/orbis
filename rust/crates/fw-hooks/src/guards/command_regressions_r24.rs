//! Twenty-third review round: a `\$` or a `` \` `` in double quotes is plain text, and a part of a
//! text that nests too deep does not hide what the other parts do.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, coded, denied};
use super::deobfuscate::{normalize_for_detection, ScanBudget};
use super::lex_words;
use super::script_text::Steps;
use super::shell::{inspect, split, Finding, NESTING};
use std::time::{Duration, Instant};

const DESTRUCTIVE: &str = "hardline-destructive";
const GUARD: &str = "self_repo_guard";
/// Far more than the slowest debug build needs, and far less than a scan without a limit.
const LIMIT: Duration = Duration::from_secs(20);
/// Removes the files that a substitution lists, in a group inside another substitution.
const REMOVAL: &str = "x=$({ read -r f; rm -f \"$f\"; } < <(find .collab -type f))";

/// `${a:-${a:-...x}}` with this many levels.
fn expansions(levels: usize) -> String {
    format!("{}x{}", "${a:-".repeat(levels), "}".repeat(levels))
}

#[test]
fn an_escaped_dollar_does_not_open_an_expansion() {
    coded(
        DESTRUCTIVE,
        &[
            "echo \"\\${\"; rm -rf /; echo \"}\"",
            "echo \"\\${\"\nrm -rf /\necho \"}\"",
            "echo \"\\${\"\nrm -rf ~\necho \"}\"",
            "echo \"\\${\" && rm -rf / && echo \"}\"",
            "cat \"\\${\" <(rm -rf /) \"}\"",
            "tee \"\\${\" >(rm -rf /) \"}\"",
            "echo \"\\${\"<(rm -rf /)\"}\"",
            "echo \"a\\${b\"; rm -rf /; echo \"}\"",
            "echo \"\\\\\\${\"; rm -rf /; echo \"}\"",
            "echo \"\\$\\${\"; rm -rf /; echo \"}\"",
            "echo \"$$\\${\"; rm -rf /; echo \"}\"",
            "echo \"\\`\\${\"; rm -rf /; echo \"}\"",
            "echo \"C:\\\\\\${\"; rm -rf /; echo \"}\"",
            // Quotes, escapes, and characters that are not shown between the `$` and the `{`.
            "echo \"$\"\"{\"; rm -rf /; echo \"}\"",
            "echo \"$\\{\"; rm -rf /; echo \"}\"",
            "echo \"$\u{200b}{\"; rm -rf /; echo \"}\"",
            "echo \"\u{ff04}{\"; rm -rf /; echo \"}\"",
            "echo \"$\u{ff5b}\"; rm -rf /; echo \"}\"",
            // The inner shell reads the text without the escapes of the outer one.
            "bash -c \"echo \\\"\\\\\\${\\\"; rm -rf /; echo \\\"}\\\"\"",
            "bash -c 'echo \"\\${\"; rm -rf /; echo \"}\"'",
            "bash -c \"rm -rf \\\"\\${HOME}\\\"\"",
            "x=$(echo \"\\${\"; rm -rf /; echo \"}\")",
        ],
        false,
    );
    coded(
        GUARD,
        &[
            "echo \"\\${\"; rm -rf .collab; echo \"}\"",
            "echo \"\\${\"; find .collab -type f | xargs rm -f; echo \"}\"",
        ],
        false,
    );
    allowed(
        &[
            "echo \"${x:-<(rm -rf /)}\"",
            "echo \"\\${\"; ls build; echo \"}\"",
            "echo \"\\${x:-<(rm -rf /)}\"",
            "echo \"\\${HOME} is \\$HOME\"",
            "echo \"${x:-\"; rm -rf /; \"}\"",
        ],
        false,
    );
}

#[test]
fn an_escaped_dollar_does_not_hide_a_forced_push() {
    branches(
        "deny",
        &[
            "echo \"\\${\"; git push --force origin main; echo \"}\"",
            "echo \"\\${\"\ngit push --force origin main\necho \"}\"",
            "cat \"\\${\" <(git push --force origin main) \"}\"",
            "echo \"$\"\"{\"; git push --force origin main; echo \"}\"",
        ],
    );
}

#[test]
fn double_quotes_take_the_backslash_from_what_it_escapes() {
    for (text, word) in [
        (r#""\${""#, "${"),
        (r#""\$x""#, "$x"),
        (r#""\\\$x""#, r"\$x"),
        (r#""\$$x""#, "$$x"),
        (r#""\`x\`""#, "`x`"),
        (r#""a\bc""#, r"a\bc"),
        (r#""C:\dir""#, r"C:\dir"),
    ] {
        let found = split(text);
        assert_eq!(found, Ok(vec![vec![word.to_owned()]]), "{text}");
    }
    for (text, expected) in [
        (r#""\${""#, r#""\${""#),
        (r#""$""{""#, r#""\${""#),
        (r#""\$${x}""#, r#""\$${x}""#),
        ("\"$\u{200b}{\"", r#""\${""#),
        (r"${x}", r"${x}"),
        (r"$${x}", r"$${x}"),
    ] {
        let got = normalize_for_detection(text, false, &mut ScanBudget::default());
        assert_eq!(got.as_deref(), Ok(expected), "{text}");
    }
}

#[test]
fn deep_expansions_do_not_hide_a_removal() {
    let deep = expansions(33);
    coded(
        GUARD,
        &[
            &format!("{REMOVAL}; echo {deep}"),
            &format!("echo {deep}; {REMOVAL}"),
            &format!("{REMOVAL}; {}", "${x ".repeat(600)),
            &format!("{REMOVAL}; echo \"{deep}\""),
            &format!("{REMOVAL}\necho {deep}"),
            &format!("echo {deep}\n{REMOVAL}"),
            &format!("{REMOVAL}; echo {}", "{a,".repeat(40)),
            &format!("echo {deep}; {REMOVAL}; echo {deep}"),
            // More steps than one reader has.
            &format!("{REMOVAL}; echo {}", "${a:-b ".repeat(8_000)),
            &format!("{REMOVAL}; echo {}", "{a,".repeat(15_000)),
            &format!("{REMOVAL}; echo {}", expansions(31).repeat(200)),
        ],
        false,
    );
    // Without a removal, what was not read needs a decision.
    let harmless = REMOVAL.replace(".collab", "build");
    for text in [
        format!("{harmless}; echo {deep}"),
        format!("echo {deep}; {harmless}"),
    ] {
        assert_eq!(
            inspect(&text, Some("/src/example"), false),
            Some(Finding::ParserBudgetExceeded),
            "{text}"
        );
    }
    allowed(&[&format!("{harmless}; echo {}", expansions(4))], false);
}

#[test]
fn a_deep_expansion_leaves_steps_for_other_texts() {
    let read = |steps: &Steps, text: &str| {
        let found = steps.charged(|left| lex_words::param(text, 1, false, false, left));
        found.flatten().is_some()
    };
    let steps = Steps::default();
    assert!(!read(&steps, &expansions(NESTING + 1)));
    assert!(steps.incomplete() && !steps.exhausted());
    assert!(read(&steps, &expansions(NESTING)));

    let long = format!("${{{}}}", "a".repeat(1 << 20));
    assert!(!read(&steps, &long));
    assert!(steps.exhausted());
    assert!(!read(&steps, "${a}"));

    // A text that nests too deep is paid for as well.
    let mut left = 1_000;
    let deep = expansions(NESTING + 1);
    assert!(lex_words::param(&deep, 1, false, false, &mut left).is_err());
    assert!(left > 0 && left < 900, "{left}");
}

#[test]
fn many_deep_expansions_end_in_time() {
    let texts = [
        "${x ".repeat(15_000),
        format!("{} ", expansions(33)).repeat(300),
        format!("\"{}\" ", expansions(33)).repeat(300),
        format!("{{ read -r f; }} < <(ls); echo {}; ", expansions(33)).repeat(200),
        "\"\\${\" <(a) ".repeat(5_000),
        "{a,".repeat(20_000),
    ];
    std::thread::scope(|scope| {
        for text in &texts {
            scope.spawn(move || {
                let text = format!("{REMOVAL}; echo {text}");
                let start = Instant::now();
                let found = inspect(&text, Some("/src/example"), false);
                let taken = start.elapsed();
                println!("{taken:?} {found:?} {:?}", &text[60..90]);
                assert!(taken < LIMIT, "{taken:?}: {:?}", &text[60..90]);
                assert!(found.is_some(), "{:?}", &text[60..90]);
            });
        }
    });
}

#[test]
fn redirections_after_deep_text_are_read() {
    denied(
        &[
            &format!(
                "echo {}; while read -r f; do rm -f \"$f\"; done < <(find .collab -type f)",
                expansions(33)
            ),
            &format!("echo {}; rm -rf /", expansions(33)),
        ],
        false,
    );
}
