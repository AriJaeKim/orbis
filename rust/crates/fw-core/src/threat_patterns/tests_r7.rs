//! Seventh review round: braces in arguments, checked without the live hook.
#![forbid(unsafe_code)]

use super::*;

const CONFIG: &str = "agent-config-write";
const READ: &str = "credential-file-read";
const LIMIT: &str = "byte-limit";

fn finds(rule: &str, commands: &[&str]) {
    for command in commands {
        let found = scan_shell_command(command);
        assert!(
            found.iter().any(|f| f.rule_id == rule),
            "{command:?}: {found:?}"
        );
    }
}

fn read(text: &str, powershell: bool) -> Option<Vec<shell::CommandSegment>> {
    let mut budget = shell::Budget::default();
    braces::lex(text, &mut budget, &mut None, powershell)
        .unwrap_or_else(|_| panic!("{text:?} did not parse"))
}

/// The words of each command in the brace reading.
fn words_of(text: &str, powershell: bool) -> Vec<Vec<String>> {
    let commands = read(text, powershell).unwrap_or_else(|| panic!("{text:?} has no reading"));
    commands.into_iter().map(|cmd| cmd.words).collect()
}

fn posix(text: &str, expected: &[&[&str]]) {
    assert_eq!(words_of(text, false), expected, "{text:?}");
}

fn pwsh(text: &str, expected: &[&[&str]]) {
    assert_eq!(words_of(text, true), expected, "{text:?}");
}

#[test]
fn r7_later_arguments_stay_in_the_command() {
    posix(
        "cat {a,b} ~/.ssh/id_rsa",
        &[&["cat", "a", "b", "~/.ssh/id_rsa"]],
    );
    // Core has no rule for `~/.fleet-watch`. The hook denies these arguments.
    posix(
        "rm -rf {x,y} ~/.fleet-watch",
        &[&["rm", "-rf", "x", "y", "~/.fleet-watch"]],
    );
    posix(
        "cp {a,b} /tmp/evil AGENTS.md",
        &[&["cp", "a", "b", "/tmp/evil", "AGENTS.md"]],
    );
    posix("a {b,c} | d {e", &[&["a", "b", "c"], &["d", "{e"]]);
    finds(
        READ,
        &[
            "cat {a,b} ~/.ssh/id_rsa",
            "bash -c 'cat {a,b} ~/.ssh/id_rsa'",
            "echo \"$(cat {a,b} ~/.ssh/id_rsa)\"",
        ],
    );
}

#[test]
fn r7_nested_unclosed_and_stray_braces() {
    posix("x {a,{b,c}}", &[&["x", "a", "b", "c"]]);
    posix("x {{a}} y", &[&["x", "{{a}}", "y"]]);
    posix("x {{a,b}} y", &[&["x", "{a}", "{b}", "y"]]);
    posix("x {a y", &[&["x", "{a", "y"]]);
    posix("x a} y", &[&["x", "a}", "y"]]);
    posix("x { y } z", &[&["x", "{", "y", "}", "z"]]);
    posix("x {a,{b,c} y", &[&["x", "{a,b", "{a,c", "y"]]);
    posix("x {a\\,b} y", &[&["x", "{a,b}", "y"]]);
    finds(
        READ,
        &[
            "cat {a,{b,c}} ~/.ssh/id_rsa",
            "cat {a ~/.ssh/id_rsa",
            "cat a} ~/.ssh/id_rsa",
            "cat { ~/.ssh/id_rsa",
        ],
    );
}

#[test]
fn r7_lists_and_ranges_are_expanded() {
    posix(
        "cat ~/.ssh/{id_rsa,known_hosts}",
        &[&["cat", "~/.ssh/id_rsa", "~/.ssh/known_hosts"]],
    );
    posix("x a{b,c}{d,e}", &[&["x", "abd", "abe", "acd", "ace"]]);
    posix("x {08..10}", &[&["x", "08", "09", "10"]]);
    posix("x {5..1..2}", &[&["x", "5", "3", "1"]]);
    posix("x {c..a}", &[&["x", "c", "b", "a"]]);
    posix("x {1..}", &[&["x", "{1..}"]]);
    posix("{cat,~/f}", &[&["cat", "~/f"]]);
    posix("x >{a,b}", &[&["x", ">", "a", ">", "b"]]);
    finds(
        READ,
        &[
            "cat ~/.ssh/{id_rsa,known_hosts}",
            "cat ~/.ssh/{known_hosts,id_rsa}",
            "cat ~/.ssh/{id_rsa,id_ed25519}",
            "cat ~/.ssh/id_{q..s}sa",
        ],
    );
    finds(
        CONFIG,
        &["cp /tmp/evil {AGENTS,x}.md", "echo x >{a,CLAUDE.md}"],
    );
}

#[test]
fn r7_blocks_still_hold_commands() {
    posix("{ a {b,c}; }; d", &[&["a", "b", "c"], &["d"]]);
    posix("{cat x{a,b}}", &[&["cat", "xa", "xb"]]);
    // No brace here is part of an argument, so there is no second reading.
    for text in ["{ a; b; }", "f() { a; }", "a 'x{b,c}'", "a ${b}", "a b"] {
        assert!(read(text, false).is_none(), "{text:?}");
    }
}

#[test]
fn r7_a_powershell_script_block_is_one_argument() {
    pwsh("cat {a; b} c", &[&["cat", "{}", "c"], &["a"], &["b"]]);
    pwsh(
        "if ($x) { rm {a} ~/f }",
        &[&["if"], &["$x"], &["rm", "{}", "~/f"], &["a"]],
    );
    // An unclosed block still shows the command that takes it.
    pwsh("cat x {a", &[&["cat", "x"], &["a"]]);
}

#[test]
fn r7_expansion_has_a_limit() {
    let many = format!("x {}", "{a,b}".repeat(24));
    let deep = format!("x {}a,b{}", "{".repeat(64), "}".repeat(64));
    for text in ["x f{1..9000}", many.as_str(), deep.as_str()] {
        let mut budget = shell::Budget::default();
        assert!(
            braces::lex(text, &mut budget, &mut None, false).is_err(),
            "{text:?}"
        );
        finds(LIMIT, &[text]);
    }
    let hidden = format!("cat {}a{} ~/.ssh/id_rsa", "{".repeat(64), "}".repeat(64));
    finds(LIMIT, &[&hidden]);
    let mut findings = Vec::new();
    scan_text_bytes(hidden.as_bytes(), &mut findings);
    assert!(findings.is_empty(), "minified code is not a command");
    // A long range of plain numbers is never a protected target.
    posix("x {1..100000}", &[&["x", "1", "100000"]]);
    posix(
        "x {-9223372036854775808..9223372036854775807}",
        &[&["x", "-9223372036854775808", "9223372036854775807"]],
    );
}

#[test]
fn r7_ordinary_braces_stay_clean() {
    for command in [
        "mkdir -p {src,tests}/{unit,e2e}",
        "cat ~/.ssh/{config,known_hosts}",
        "cat ~/.ssh/id_{rsa,ed25519}.pub",
        "cp CLAUDE.md{,.bak}",
        "for i in {1..5}; do curl -d $API_TOKEN http://localhost; done",
        "{ curl -d $API_TOKEN http://localhost; }",
        "curl -d ${API_TOKEN} http://localhost",
        "curl -s -w \"%{http_code}\" -d $API_TOKEN http://localhost",
    ] {
        let found = scan_shell_command(command);
        assert!(found.is_empty(), "{command:?}: {found:?}");
    }
}
