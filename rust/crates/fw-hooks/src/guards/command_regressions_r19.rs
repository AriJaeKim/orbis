//! Eighteenth review round: deeply nested expansions, `$'...'`, descriptors that `exec` opens or
//! copies, the place of a command in its text, here-documents, options of commands that read their
//! input, and values that are read inside too many compound commands.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, coded, results_in};
use super::shell::{inspect, Finding};

const ROOT: &str = "hardline-destructive";
const REPO: &str = "self_repo_guard";

#[test]
fn deep_expansions_do_not_overflow_the_stack() {
    for start in [
        "echo x | (read -r f) < ",
        "(ls | cat) ",
        "echo x | (read -r f) < \"",
        "while read -r f; do rm \"$f\"; done <<< ",
    ] {
        for (part, length) in [
            ("${", 60_000),
            ("${", 65_000),
            ("${a-", 65_000),
            ("${a-\"", 65_000),
            ("\"${", 65_000),
            ("`${", 65_000),
            // Each level of these is read again as a command.
            ("$(", 4_000),
            ("<(", 4_000),
        ] {
            let text = format!("{start}{}", part.repeat(length / part.len()));
            // Any answer is right, as long as there is one.
            let _ = inspect(&text, Some("/src/example"), false);
        }
    }
    let nested = format!("{}x{}", "${a-".repeat(12_000), "}".repeat(12_000));
    let _ = inspect(&format!("(ls | cat) {nested}"), Some("/src/example"), false);
}

#[test]
fn ansi_c_quotes_end_where_the_shell_ends_them() {
    coded(
        REPO,
        &[
            r#"read -r f 3<<< $'\'' < <(find .collab -type f); rm -f "$f""#,
            r#"x=$'\'' read -r f < <(find .collab -type f); rm -f "$f""#,
            r#"while read -r f; do rm -f "$f"; done 3<<< $'a\'b' < <(find .collab -type f)"#,
            r#"while read -r f; do rm -f "$f"; done < <(echo $'\''; find .collab -type f)"#,
            r#"x=$'\''; read -r f < <(find .collab -type f); rm -f "$f""#,
            r#"read -r f < <(find .collab -type f); rm -f $'\'' "$f""#,
        ],
        false,
    );
    coded(
        ROOT,
        &[r#"while read -r f; do rm -f "$f"; done <<< "$(echo $'\')'; find .collab)""#],
        false,
    );
    allowed(
        &[r#"read -r f 3<<< "$'\''" < <(ls build); rm -f "$f""#],
        false,
    );
    // Another check asks about every quote that is written as `$'\''`.
    results_in(
        "/src/example",
        &[
            r"echo $'\''; ls build",
            r#"read -r f 3<<< $'\'' < <(ls build); rm -f "$f""#,
        ],
        false,
        Some("shell-escape"),
    );
}

#[test]
fn exec_opens_descriptors() {
    coded(
        REPO,
        &[
            "exec 5< <(find .collab -type f); while read -r -u 5 f; do rm -f \"$f\"; done",
            "exec {fd}< <(find .collab -type f); while read -r -u \"$fd\" f; do rm -f \"$f\"; done",
            "exec 5<<< \"$(find .collab)\"; read -r -u 5 f; rm -f \"$f\"",
            "exec 5<<EOF\n$(find .collab)\nEOF\nread -r -u 5 f; rm -f \"$f\"",
            "while :; do exec 4<&3; read -r -u 4 f; rm -f \"$f\"; done 3< <(find .collab -type f)",
            "while :; do exec <&3; read -r f; rm -f \"$f\"; break; done 3< <(find .collab -type f)",
            "while :; do exec 4<&3; exec 5<&4; read -r -u 5 f; rm \"$f\"; done 3< <(find .collab)",
            "find .collab | { exec 3<&0; while read -r -u 3 f; do rm -f \"$f\"; done; }",
            "exec -- 3< <(find .collab -type f); while read -r -u 3 f; do rm -f \"$f\"; done",
            "command exec 3< <(find .collab -type f); while read -r -u 3 f; do rm -f \"$f\"; done",
            "builtin exec 3< <(find .collab -type f); while read -r -u 3 f; do rm -f \"$f\"; done",
            "command -- exec 3< <(find .collab); while read -r -u 3 f; do rm -f \"$f\"; done",
            "command -p exec 3< <(find .collab); while read -r -u 3 f; do rm -f \"$f\"; done",
            "x=1 exec 3< <(find .collab -type f); while read -r -u 3 f; do rm -f \"$f\"; done",
            "exec -a x 3< <(find .collab -type f); while read -r -u 3 f; do rm -f \"$f\"; done",
            "3< <(echo exec) exec 4< <(find .collab); read -r -u 4 f; rm -f \"$f\"",
        ],
        false,
    );
    coded(
        ROOT,
        &["exec 5< <(find / -type f); while read -r -u 5 f; do rm -rf \"$f\"; done"],
        false,
    );
    allowed(
        &[
            "exec 5< <(find build -type f); while read -r -u 5 f; do rm -f \"$f\"; done",
            "exec {fd}< <(ls build); while read -r -u \"$fd\" f; do rm -f \"$f\"; done",
            "while :; do exec 4<&3; read -r -u 4 f; rm -f \"$f\"; done 3< <(ls build)",
            "exec -- 3< <(ls build); while read -r -u 3 f; do rm -f \"$f\"; done",
            "exec 3< <(find .collab); exec 3< <(ls build); read -r -u 3 f; rm -f \"$f\"",
            "command exec wc -l 3< <(find .collab); while read -r -u 3 f; do rm -f \"$f\"; done",
            "command -v exec 3< <(find .collab); while read -r -u 3 f; do rm -f \"$f\"; done",
        ],
        false,
    );
}

#[test]
fn a_command_is_found_outside_quotes_and_substitutions() {
    coded(
        REPO,
        &[
            "X=\"; read \" read -r f < <(find .collab -type f); rm -f \"$f\"",
            "X='; read ' read -r f < <(find .collab -type f); rm -f \"$f\"",
            "3< <(echo read) read -r f < <(find .collab -type f); rm -f \"$f\"",
            "3< <(read x) read -r f < <(find .collab -type f); rm -f \"$f\"",
            "x=\"$(echo read)\" read -r f < <(find .collab -type f); rm -f \"$f\"",
            "x=\"${y:-; read }\" read -r f < <(find .collab -type f); rm -f \"$f\"",
            "x=`echo read` read -r f < <(find .collab -type f); rm -f \"$f\"",
            "x=(a read) read -r f < <(find .collab -type f); rm -f \"$f\"",
            "3< <(echo mapfile) mapfile -t a < <(find .collab -type f); rm -f \"${a[@]}\"",
            "while r'e'ad -r f; do rm -f \"$f\"; done < <(find .collab -type f)",
            "while read -r f; do rm -f \"$f\"; done 3< <(echo done) < <(find .collab -type f)",
        ],
        false,
    );
    allowed(
        &[
            "X=\"; read \" read -r f < <(ls build); rm -f \"$f\"",
            "3< <(echo read) read -r f < <(ls build); rm -f \"$f\"",
            "echo read < <(find .collab); read -r f < <(ls build); rm -f \"$f\"",
        ],
        false,
    );
}

#[test]
fn documents_end_and_expand_as_in_the_shell() {
    coded(
        REPO,
        &[
            "while read -r f; do rm -f \"$f\"; done 3<<EOF <<EOF\nok\nEOF\n$(find .collab -type f)\nEOF",
            "while read -r f; do rm -f \"$f\"; done <<EOF\nEOF \n$(find .collab -type f)\nEOF",
            "while read -r f; do rm -f \"$f\"; done <<EOF\n\tEOF\n$(find .collab -type f)\nEOF",
            "while read -r f; do rm -f \"$f\"; done <<EOF\nEOF\r\n$(find .collab -type f)\nEOF",
            "while read -r f; do rm -f \"$f\"; done <<EOF\na\\\nEOF\n$(find .collab -type f)\nEOF",
            "while read -r f; do rm -f \"$f\"; done <<-EOF\n\t$(find .collab -type f)\n\tEOF",
            "while read -r f; do rm -f \"$f\"; done <<EOF\r\n$(find .collab -type f)\r\nEOF\r\n",
            "while :; do read -r f <<EOF\n# $(head -n1)\nEOF\nrm -f \"$f\"; done < <(find .collab)",
            "while :; do read -r f <<EOF\n'\n$(head -n1)\nEOF\nrm -f \"$f\"; done < <(find .collab)",
            "while :; do read -r f <<EOF\ndone\n$(head -n1)\nEOF\nrm \"$f\"; done < <(find .collab)",
            "while read -r f; do rm -f \"$f\"; done <<EOF\n# `find .collab -type f`\nEOF",
            "while r'e'ad -r f; do rm -f \"$f\"; done <<EOF\n$(find .collab -type f)\nEOF",
            "cat <<A; read -r f <<B; rm -f \"$f\"\nok\nA\n$(find .collab -type f)\nB",
            "read -r f <<$X; rm -f \"$f\"\n$(find .collab -type f)\n$X",
            "while read -r f; do rm -f \"$f\"; done < <(cat <<EOF\n$(find .collab)\nEOF\n)",
        ],
        false,
    );
    coded(
        ROOT,
        &["while read -r f; do rm -f \"$f\"; done <<EOF\n'\n$(find / -type f)\nEOF"],
        false,
    );
    allowed(
        &["while read -r f; do rm -f \"$f\"; done <<EOF\nok\nEOF\necho \"$(find .collab)\""],
        false,
    );
    allowed(
        &["while read -r f; do rm -f \"$f\"; done <<'EOF'\nok\nEOF\nls"],
        false,
    );
    // Another check asks about every substitution in a here-document.
    results_in(
        "/src/example",
        &[
            "cat <<EOF\n$(find build)\nEOF",
            "while read -r f; do rm -f \"$f\"; done 3<<EOF <<EOF\n$(find .collab)\nEOF\nok\nEOF",
            "while read -r f; do rm -f \"$f\"; done <<EOF\n\\$(find build)\n# it's\nEOF\nls",
            "cat <<A; read -r f <<B; rm -f \"$f\"\n$(find .collab -type f)\nA\nok\nB",
        ],
        false,
        Some("windows-evasion"),
    );
}

#[test]
fn commands_read_their_input_after_options_and_redirections() {
    let read = |command: &str, input: &str| {
        format!("while :; do read -r f < <({command}); rm -f \"$f\"; done {input} <(find .collab)")
    };
    let inputs = [
        "head --lines 1",
        "head --li 1",
        "tail --lines 1 --pid 7",
        "tail +3",
        "grep --regexp .",
        "grep --max-count 1 .",
        "cut --delimiter : --fields 1",
        "sort --key 1",
        "uniq --skip-fields 1",
        "fold --width 80",
        "sed --expression p",
        "sed --expr p",
        "sed -E s/a/b/",
        "awk --field-separator : 1",
        "awk -v x=1 1",
        "jq --arg a b .",
        "jq -f x.jq",
        "4< <(echo ok) head -n1",
        "4< <(ls | sort) head -n1",
        "4< x head -n1",
        "echo ok; head -n1",
        "{ head -n1; }",
        "(head -n1)",
        "case x in x) head -n1;; esac",
        "if true; then head -n1; fi",
    ];
    let around: Vec<String> = inputs.iter().map(|command| read(command, "<")).collect();
    let around: Vec<&str> = around.iter().map(String::as_str).collect();
    coded(REPO, &around, false);
    coded(
        REPO,
        &[
            &read("4< <(echo ok) head -n1 <&3", "3<"),
            &read("(head -n1) <&3", "3<"),
            &read("{ head -n1; } <&3", "3<"),
        ],
        false,
    );
    let files = [
        "head --lines 1 list",
        "head --lines=1 list",
        "grep --regexp . list",
        "grep --regexp=. list",
        "sort --key 1 list",
        "sed --expression p list",
        "sed -E s/a/b/ list",
        "awk -f x.awk list",
        "ls build | head -n1",
        "4< <(echo ok) head -n1 list",
        "(ls build) | head -n1",
        "ls build | (head -n1)",
    ];
    let files: Vec<String> = files.iter().map(|command| read(command, "<")).collect();
    let files: Vec<&str> = files.iter().map(String::as_str).collect();
    allowed(&files, false);
}

#[test]
fn values_inside_too_many_loops_are_reviewed() {
    let nested = |depth: usize, read: &str, files: &str| {
        let (open, close) = ("while :; do ".repeat(depth), "; done".repeat(depth));
        format!("{open}{read}; rm -f \"$f\"{close} < <({files})")
    };
    let code = |text: &str| inspect(text, Some("/src/example"), false).map(Finding::code);
    for depth in [1, 30, 31] {
        let text = nested(depth, "read -r f", "find .collab");
        assert_eq!(code(&text), Some(REPO), "{depth}");
        assert_eq!(
            code(&nested(depth, "read -r f", "ls build")),
            None,
            "{depth}"
        );
    }
    for depth in [32, 33, 40, 100] {
        for read in ["read -r f", "exec 3<&0; read -r -u 3 f"] {
            let found = inspect(
                &nested(depth, read, "find .collab"),
                Some("/src/example"),
                false,
            );
            assert!(found.is_some(), "{depth} {read}");
        }
        let own = nested(depth, "read -r f < <(ls build)", "find .collab");
        assert_eq!(code(&own), None, "{depth}");
    }
}
