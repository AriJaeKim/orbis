//! Twentieth review round: groups inside substitutions, the `$$` before a parenthesis, `case`
//! patterns and quoted expansions around a substitution, and many reads of one here-document.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, coded, denied};
use super::shell::{inspect, Finding};
use std::time::{Duration, Instant};

const REPO: &str = "self_repo_guard";
/// Far more than the slowest debug build needs, and far less than a scan without a limit.
const LIMIT: Duration = Duration::from_secs(20);

#[test]
fn a_group_inside_a_substitution_takes_its_own_redirections() {
    coded(
        REPO,
        &[
            "cat <<< $({ read -r f; rm -f \"$f\"; } < <(find .collab -type f))",
            "cat <<< $( ( read -r f; rm -f \"$f\" ) < <(find .collab -type f) )",
            "cat < <({ read -r f; rm -f \"$f\"; } < <(find .collab -type f))",
            "x=$({ read -r f; rm -f \"$f\"; } < <(find .collab -type f))",
            "x=$((read -r f; rm -f \"$f\") < <(find .collab -type f))",
            "x=`{ read -r f; rm -f \"$f\"; } < <(find .collab -type f)`",
            "x=\"$({ read -r f; rm -f \"$f\"; } < <(find .collab -type f))\"",
            "x=${y:-$({ read -r f; rm -f \"$f\"; } < <(find .collab -type f))}",
            "echo $(true; { read -r f; rm -f \"$f\"; } < <(find .collab -type f); true)",
            "x=$({ { read -r f; rm -f \"$f\"; }; } < <(find .collab -type f))",
            "x=$({ (read -r f; rm -f \"$f\"); } < <(find .collab -type f))",
            "x=$( (while read -r f; do rm -f \"$f\"; done) < <(find .collab -type f))",
            "x=$({ read -r f; rm -f \"$f\"; } <<< \"$(find .collab -type f)\")",
            "x=$({ read -r f; rm -f \"$f\"; } <<A\n$(find .collab -type f)\nA\n)",
            "{ x=$( (read -r f; rm -f \"$f\") ); } < <(find .collab -type f)",
            "x=$(y=$({ read -r f; rm -f \"$f\"; } < <(find .collab -type f)))",
            "tee >({ read -r f; rm -f \"$f\"; } < <(find .collab -type f))",
            "x=$(if true; then { read -r f; rm -f \"$f\"; } < <(find .collab -type f); fi)",
            "x=$({ y=$((1+2)); read -r f; rm -f \"$f\"; } < <(find .collab -type f))",
            "cat < <({ y=$((1+2)); read -r f; rm -f \"$f\"; } < <(find .collab -type f))",
            "x=$({ # note )\nread -r f; rm -f \"$f\"; } < <(find .collab -type f))",
            "x=$({ echo a # )\nread -r f; rm -f \"$f\"; } < <(find .collab -type f))",
            "x=$({ y=$(echo ${v/ #/x}); read -r f; rm -f \"$f\"; } < <(find .collab -type f))",
        ],
        false,
    );
    allowed(
        &[
            "cat <<< $({ read -r f; rm -f \"$f\"; } < <(find build -type f))",
            "cat <<< $( ( read -r f; rm -f \"$f\" ) < <(find build -type f) )",
            "x=$({ read -r f; echo \"$f\"; } < <(find .collab -type f))",
            "x=$({ read -r f; } < <(find .collab -type f); rm -f build/a)",
            "x=$({ read -r f < <(ls build); rm -f \"$f\"; } < <(find .collab -type f))",
            "x=$((1 + 2)); echo ${x} | cat",
        ],
        false,
    );
}

#[test]
fn a_group_ends_at_its_own_parenthesis_or_brace() {
    coded(
        REPO,
        &[
            "( read -r f; echo ${x}; rm -f \"$f\" ) < <(find .collab -type f)",
            "{ read -r f; echo a | tee >(cat); rm -f \"$f\"; } < <(find .collab -type f)",
            "( read -r f; echo a}; rm -f \"$f\" ) < <(find .collab -type f)",
            "( case a in a) read -r f; rm -f \"$f\";; esac ) < <(find .collab -type f)",
            "( case a in a) read -r f;; esac; rm -f \"$f\" ) < <(find .collab -type f)",
            "case a in a) read -r f; rm -f \"$f\";; esac < <(find .collab -type f)",
            "case a in a) { read -r f; rm -f \"$f\"; } < <(find .collab -type f);; esac",
            "case a in (a) (read -r f; rm -f \"$f\") < <(find .collab -type f);; esac",
            "f() { read -r f; rm -f \"$f\"; } < <(find .collab -type f); f",
            "f() ( read -r f; rm -f \"$f\" ) < <(find .collab -type f); f",
        ],
        false,
    );
    allowed(
        &[
            "( read -r f; echo ${x}; rm -f \"$f\" ) < <(find build -type f)",
            "( case a in a) read -r f; rm -f \"$f\";; esac ) < <(find build -type f)",
            "case a in a) { read -r f; rm -f \"$f\"; } < <(find build -type f);; esac",
            "f() { read -r f; rm -f \"$f\"; } < <(find build -type f); f",
        ],
        false,
    );
}

#[test]
fn a_process_id_does_not_start_a_substitution() {
    coded(
        REPO,
        &[
            "while read -r f; do rm -f \"$f\"; done <<EOF\n$$('\n$(find .collab -type f)\n')\nEOF",
            "while read -r f; do rm -f \"$f\"; done <<EOF\n$$(\"\n$(find .collab -type f)\nEOF",
            "read -r f <<EOF\n$\\\n$('\n$(find .collab -type f)\n')\nEOF\nrm -f \"$f\"",
        ],
        false,
    );
    denied(
        &[
            "echo \"$$(' $(rm -rf /) ')\"",
            "cat <<EOF\n$$('\n$(rm -rf /)\n')\nEOF",
            "echo \"$$$$(' $(rm -rf /) ')\"",
            "echo \"$$$(rm -rf /)\"",
            "cat <<EOF\n$$$(rm -rf /)\nEOF",
            "git commit -m \"$$(' $(rm -rf /) ')\"",
            "git commit -F - <<EOF\n$$('\n$(rm -rf /)\n')\nEOF",
            "x=\"$$(' $(rm -rf /) ')\"",
            "echo \"$$(' `rm -rf /` ')\"",
        ],
        false,
    );
    allowed(
        &["echo \"$$(' $(ls build) ')\"", "echo \"pid $$ (main)\""],
        false,
    );
}

#[test]
fn a_case_pattern_does_not_end_a_substitution() {
    coded(
        REPO,
        &[
            "x=$(case a in a) < <(find .collab -type f) read -r f; rm -f \"$f\";; esac)",
            "x=$(case a in (a) < <(find .collab -type f) read -r f; rm -f \"$f\";; esac)",
            "x=$(case a in b|a) < <(find .collab -type f) read -r f; rm -f \"$f\";; esac)",
            "x=$(case a in @(a|b)) < <(find .collab -type f) read -r f; rm -f \"$f\";; esac)",
            "x=`case a in a) < <(find .collab -type f) read -r f; rm -f \"$f\";; esac`",
            "x=$(case b in a) ;; b) < <(find .collab -type f) read -r f; rm -f \"$f\";; esac)",
            "x=$( (case a in a) < <(find .collab -type f) read -r f; rm -f \"$f\";; esac) )",
            "< <(find .collab -type f) $(case a in a) esac) read -r f; rm -f \"$f\"",
        ],
        false,
    );
    allowed(
        &[
            "x=$(case a in a) < <(find build -type f) read -r f; rm -f \"$f\";; esac)",
            "x=$(case a in a) ls build;; esac); rm -f \"$x\"",
        ],
        false,
    );
}

#[test]
fn a_quoted_expansion_with_quotes_keeps_the_places_of_commands() {
    coded(
        REPO,
        &[
            "x=\"${y:-$(read -r a; echo \"a\")}\" read -r f < <(find .collab -type f) $(read -r h < <(ls build)); rm -f \"$f\"",
            "x=\"b ${y:-$(read -r a < <(ls build); echo \"a\")}\" read -r f < <(find .collab -type f); rm -f \"$f\"",
            "x=\"\\\"${y:-`read -r a < <(ls build); echo \"a\"`}\" read -r f < <(find .collab -type f); rm -f \"$f\"",
            "echo \"$$${y:-$(read -r a < <(ls build); echo \"a\")}\"; read -r f < <(find .collab -type f); rm -f \"$f\"",
            "x=\"${y:-$(read -r f < <(find .collab -type f); rm -f \"$f\")}\"",
        ],
        false,
    );
    allowed(
        &[
            "x=\"${y:-$(read -r a < <(ls build); echo \"a\")}\"; read -r f < <(find build -type f); rm -f \"$f\"",
            "x=\"${y:-\"a\"}\" read -r f < <(ls build); rm -f \"$f\"",
        ],
        false,
    );
}

#[test]
fn many_reads_of_one_document_end_in_time() {
    let lines = "read a <<A\n".repeat(1000);
    let line = "read a <<A; ".repeat(1000);
    for text in [
        lines,
        line.clone(),
        format!("x=$({line}"),
        format!("{line}\n`{line}`"),
        "read a <<< $(cat <<A); ".repeat(700),
    ] {
        let start = Instant::now();
        let found = inspect(&text, Some("/src/example"), false);
        let taken = start.elapsed();
        assert!(taken < LIMIT, "{taken:?}: {:?}", &text[..24]);
        // A text that was not read to the end is never allowed.
        assert_eq!(
            found,
            Some(Finding::ParserBudgetExceeded),
            "{:?}",
            &text[..24]
        );
    }
    // One long document is read to its end.
    let body = "a plain line of the text\n".repeat(400);
    for command in ["while read -r l; do echo \"$l\"; done", "read -r l"] {
        let text = format!("{command} <<A\n{body}A");
        assert_eq!(inspect(&text, Some("/src/example"), false), None);
    }
}

#[test]
fn the_windows_reading_shares_the_steps() {
    let reads = "read a <<A; ".repeat(1000);
    let text = format!("echo ^a; {reads}\n`echo a`");
    assert_eq!(
        inspect(&text, Some("/src/example"), false),
        Some(Finding::ParserBudgetExceeded)
    );
}
