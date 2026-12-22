//! Eleventh review round: the word rules of `env -S`, many braces before a quoted script, bundled
//! options of `xargs`, PowerShell arrays with quoted dashes, `printf -v` of a program, and more
//! ways to remove or replace the grants folder.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::{
    config, evaluate,
    shell::{inspect, Finding},
    ALLOW, BRANCHES,
};
use serde_json::{json, Value};

fn check(items: &[&str], ps: bool, expected: &str, ok: fn(Option<Finding>) -> bool) {
    let wrong: Vec<String> = items
        .iter()
        .map(|text| (text, inspect(text, Some("/src/example"), ps)))
        .filter(|(_, result)| !ok(*result))
        .map(|(text, result)| format!("{text:?}: {result:?}"))
        .collect();
    assert!(
        wrong.is_empty(),
        "expected {expected} (ps={ps}):\n{}",
        wrong.join("\n")
    );
}

fn denied(items: &[&str], ps: bool) {
    check(items, ps, "deny", |r| r.is_some_and(Finding::is_deny));
}

fn allowed(items: &[&str], ps: bool) {
    check(items, ps, "allow", |r| r.is_none());
}

/// Reports a decision for each rule code, so that a stronger rule cannot hide a missing one.
fn coded(code: &str, items: &[&str], ps: bool) {
    let wrong: Vec<String> = items
        .iter()
        .map(|text| {
            (
                text,
                inspect(text, Some("/src/example"), ps).map(Finding::code),
            )
        })
        .filter(|(_, got)| *got != Some(code))
        .map(|(text, got)| format!("{text:?}: {got:?}"))
        .collect();
    assert!(
        wrong.is_empty(),
        "expected {code} (ps={ps}):\n{}",
        wrong.join("\n")
    );
}

/// The decision of `protected_branches` for each command.
fn branches(expected: &str, items: &[&str]) {
    let cfg = config(
        &json!({
            "enabled": true,
            "modules": {
                (BRANCHES): {
                    "enabled": true,
                    "branches": ["main", "dev"],
                    "action": "deny",
                    "unqualified_push": "ask"
                }
            }
        }),
        BRANCHES,
    )
    .unwrap();
    for command in items {
        let event = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": command }
        });
        let got = match evaluate(BRANCHES, &cfg, &event) {
            Ok(raw) if raw == ALLOW => "allow".to_owned(),
            Ok(raw) => {
                let decision: Value = serde_json::from_str(&raw).unwrap();
                decision["hookSpecificOutput"]["permissionDecision"]
                    .as_str()
                    .unwrap_or("unknown")
                    .to_owned()
            }
            Err(_) => "ask".to_owned(),
        };
        assert_eq!(got, expected, "{command:?}");
    }
}

#[test]
fn a_comment_or_an_end_mark_stops_only_the_split_text() {
    denied(
        &[
            "env -S 'rm -rf #x' /",
            r"env -S 'rm\cx' -rf /",
            r"env -S 'rm -rf /\cx'",
            "env -S '#' rm -rf /",
            "env -S 'A=1 #' rm -rf /",
            "env -S 'A=1;#' rm -rf /",
            r"env -S 'A=1 \c #' rm -rf /",
            "env -S 'A.B=1 #' rm -rf /",
            "env --split-string= 'A=1 #' rm -rf /",
            "env --split='#' rm -rf /",
            r#"env -S 'bash -c "rm -rf /" # x'"#,
            r#"env -S '"rm" -rf "/" #'"#,
            "echo 'rm -rf /' | env -S 'bash #x'",
        ],
        false,
    );
    branches("deny", &["env -S '#' git push origin main"]);
    // `env` does not run these, but the author can have expected it.
    denied(
        &["env -S 'cd / && rm -rf *'", "env -S 'ls; rm -rf /'"],
        false,
    );
    allowed(
        &[
            "env -S 'echo # rm -rf /'",
            r"env -S 'ls \c rm -rf /'",
            "env -S 'ls -la #x' src",
            "env -S 'printf %s a#b'",
            r#"env -S 'echo "a; rm -rf /"'"#,
        ],
        false,
    );
}

#[test]
fn escaped_blanks_of_a_split_command_are_read_both_ways() {
    denied(
        &[
            r"env -S 'rm\t-rf\t/'",
            r"env -S 'rm\n-rf\r/'",
            r"env -S 'rm\f-rf\v/'",
            r#"env -S 'bash -c rm\t-rf\t/'"#,
            r#"env -S 'bash -c "rm\_-rf\_/"'"#,
            r#"env -S 'bash -c "true\nrm -rf /"'"#,
        ],
        false,
    );
    branches("deny", &[r"env -S 'git\tpush\torigin\tmain'"]);
    allowed(
        &[
            r"env -S 'printf %s\t%s\n a b'",
            r#"env -S 'printf "%s\n" "rm -rf /"'"#,
            r"env -S 'ls\t-la'",
        ],
        false,
    );
    branches("allow", &[r"env -S 'git\tpush\torigin\tfeature'"]);
}

#[test]
fn any_number_of_braces_can_come_before_a_quoted_script() {
    let many = |word: &str, count: usize, script: &str| {
        format!("echo {} '{script}' | bash", vec![word; count].join(" "))
    };
    let script = "{rm,-rf,/};true";
    for count in [4, 5, 6, 31, 32, 33, 34, 60] {
        for word in ["{-n,}", "{-n,-e}"] {
            let text = many(word, count, script);
            denied(&[text.as_str()], false);
        }
    }
    for text in [
        many("{-n,-e}", 5, "{git,push,origin,main};true"),
        many("{-n,}", 40, "{git,push,origin,main};true"),
    ] {
        branches("deny", &[text.as_str()]);
    }
    // More readings than are made leave the result unknown, but only for a command that runs them.
    let unread = many("{-n,}", 40, "{ls,-l};true").replace(" | bash", " {a,b} {c,d} {e,f} | bash");
    coded("ParserBudgetExceeded", &[unread.as_str()], false);
    let shown = unread.replace("| bash", "| wc -c");
    allowed(
        &[
            shown.as_str(),
            r#"echo '{"a":1,"b":2}' '{"a":1,"b":2}' '{"a":1,"b":2}' '{"a":1,"b":2}' '{"a":1,"b":2}' | jq ."#,
            "echo {a,b} {c,d} {e,f} {g,h} {i,j} {k,l} | wc -w",
        ],
        false,
    );
}

#[test]
fn bundled_options_of_xargs_name_the_replaced_word() {
    denied(
        &[
            "echo / | xargs -rI{} sh -c 'rm -rf {}'",
            "echo / | xargs -tI{} bash -c 'rm -rf {}'",
            "echo / | xargs -0I{} sh -c 'rm -rf {}'",
            "echo / | xargs -0I {} sh -c 'rm -rf {}'",
            "echo / | xargs -0i sh -c 'rm -rf {}'",
            "echo / | xargs -i% sh -c 'rm -rf %'",
            "echo / | xargs -0ri% sh -c 'rm -rf %'",
            "echo / | xargs --replace= sh -c 'rm -rf {}'",
            "echo / | xargs --repl=% sh -c 'rm -rf %'",
            "echo / | xargs --repl sh -c 'rm -rf {}'",
            "echo / | xargs -0n 1 -I{} sh -c 'rm -rf {}'",
            "echo / | xargs -I% -I{} sh -c 'rm -rf {}'",
            "echo / | xargs -J % rm -rf %",
            "echo / | xargs --max-a 1 rm -rf",
            "echo / | xargs --max-lines rm -rf",
            "echo / | xargs --eof -l1 rm -rf",
        ],
        false,
    );
    branches(
        "deny",
        &["echo main | xargs -0I{} sh -c 'git push origin {}'"],
    );
    check(
        &[
            "find / -print0 | xargs -0I{} sh -c 'rm -rf {}'",
            "find / -print0 | xargs -0i sh -c 'rm -rf {}'",
            "find / -print0 | xargs -0i% sh -c 'rm -rf %'",
        ],
        false,
        "ask or deny",
        |r| r.is_some(),
    );
    allowed(
        &[
            "echo src | xargs -0I{} sh -c 'ls {}'",
            "echo src | xargs -i% sh -c 'ls %'",
            "echo a | xargs -0n 1 echo",
            "echo a | xargs --max-lines=1 --verbose echo",
        ],
        false,
    );
}

#[test]
fn a_quoted_dash_in_a_powershell_array_is_a_path() {
    denied(
        &[
            r"cd C:\work; Remove-Item -Recurse -Force -Path '-a',..\*",
            r"cd C:\work; Remove-Item -Recurse -Force -Path:'-a',..\*",
            r"cd C:\work; Remove-Item -Recurse -Force -Path:'-a=1',..\*",
            r"cd C:\; Remove-Item -Recurse -Force -Path '-a',*",
            r"cd C:\work; Remove-Item -Recurse -Force '-a',..\*",
            r"cd C:\work; Remove-Item -Recurse -Force '-a', ..\*",
            r"Remove-Item -Recurse -Force '-a',C:\",
        ],
        true,
    );
    allowed(
        &[
            r"cd C:\work; Remove-Item -Recurse -Path '-a',build",
            r"cd C:\work\app; Remove-Item -Recurse -Path build -Exclude '-a','b'",
        ],
        true,
    );
    allowed(
        &["cd /src/example/app && rsync -a --delete --exclude=a,../b build/ out/"],
        false,
    );
}

#[test]
fn a_program_named_printf_has_no_variable_option() {
    denied(
        &[
            r"/usr/bin/printf '-v\nrm -rf /' | bash",
            r"env printf '-v\nrm -rf /' | bash",
            r"env printf '-v[\nrm -rf /\n]' | bash",
        ],
        false,
    );
    allowed(
        &[
            "printf -v text 'rm -rf /' | bash",
            "printf -vtext 'rm -rf /' | bash",
            "printf '-vlist[0]' 'rm -rf /' | bash",
        ],
        false,
    );
}

#[test]
fn an_array_can_name_the_new_grants_folder() {
    coded(
        "self_repo_guard",
        &[
            "Copy-Item -Recurse other/ref,notes.md .collab",
            "Copy-Item -Recurse other/ref, notes.md .collab",
            "Copy-Item -Recurse notes.md,other/ref .collab",
            "Copy-Item -Recurse '-a',other/ref .collab",
            "cp -Recurse other/ref,notes.md .collab",
        ],
        true,
    );
    allowed(
        &[
            "Copy-Item -Recurse other/reference,notes.md .collab",
            "Copy-Item notes.md,todo.md .collab",
        ],
        true,
    );
}

#[test]
fn more_commands_remove_the_grants_folder() {
    coded(
        "self_repo_guard",
        &[
            "find .collab -exec env -S 'rm -f' {} +",
            r"find .collab -exec env -S 'rm\_-f' {} +",
            r"find .collab -type f -exec truncate -s 0 {} +",
            "find .collab -type f | xargs rm",
            "find .collab -type f -print0 | xargs -0 rm -f",
            "find .collab -type f | sort | xargs -n 1 sudo rm",
            "find .collab -type f | xargs -I{} sh -c 'rm {}'",
            "find .collab -type f | parallel rm",
            "cd .collab && find . -type f | xargs rm",
            "rsync -a --remove-source-files .collab/ x",
            "rsync -a .collab/ x --remove-source-files",
            "mv --exchange -T other .collab",
            "mv --exch .collab other",
            "rsync -a other/ref .collab",
            "rename collab old .collab",
            "rename 's/collab/x/' .collab",
        ],
        false,
    );
    allowed(
        &[
            "find .collab -type f | xargs grep x",
            "find .collab -type f | wc -l; ls build | xargs echo",
            "find .collab/notes -type f | xargs rm",
            "find src -name '*.tmp' | xargs rm",
            "find .collab -type f -exec env -S 'cat' {} +",
            "rsync -a --remove-source-files build/ .collab/notes/",
            "rsync -a .collab/ x",
            "rsync -a other/ref/ .collab",
            "mv --exchange -T a b",
            "rename old new notes.md",
        ],
        false,
    );
}

#[test]
fn values_of_rsync_options_are_not_the_destination() {
    coded(
        "self_repo_guard",
        &[
            "rsync -a --delete empty/ .collab/ --iconv utf-8",
            "rsync -a --delete empty/ .collab/ --protocol 30",
            "rsync -a --delete empty/ .collab/ --stop-after 9",
            "rsync -a --delete empty/ .collab/ --checksum-choice md5",
            "rsync -a --delete empty/ .collab/ --write-batch x",
        ],
        false,
    );
    denied(
        &[
            "rsync -a --delete empty/ / --protocol 30",
            "rsync -a --delete empty/ / --info progress2",
            "rsync -a --delete -- empty/ /",
        ],
        false,
    );
    allowed(&["rsync -a --delete .collab/ backup/ --iconv utf-8"], false);
}

#[test]
fn values_of_common_parameters_are_not_the_destination() {
    coded(
        "self_repo_guard",
        &[
            "Copy-Item -Recurse other/ref .collab -OutBuffer 1",
            "Copy-Item -Recurse other/ref .collab -ob 1",
            "Copy-Item -Recurse other/ref .collab -WarningVariable w",
            "Copy-Item -Recurse other/ref .collab -wv w",
            "Copy-Item -Recurse other/ref .collab -InformationVariable i",
            "Copy-Item -Recurse other/ref .collab -iv i",
            "Copy-Item -Recurse other/ref .collab -ProgressAction SilentlyContinue",
        ],
        true,
    );
    allowed(&["Copy-Item -Recurse other/ref backup -OutBuffer 1"], true);
}

#[test]
fn cmd_reads_a_quoted_variable_folder_as_written() {
    coded(
        "hardline-windows",
        &[
            r#"cmd /c 'cd "%USERPROFILE%\" & rd /s /q *'"#,
            r#"cmd /c 'cd "%SystemRoot%\" & rd /s /q *'"#,
        ],
        false,
    );
    // Joined `cmd` commands always ask; this one is not a hard block.
    coded(
        "windows-evasion",
        &[r#"cmd /c 'cd "%TEMP%\x\" & dir'"#],
        false,
    );
}

#[test]
fn a_short_name_of_an_env_option_can_have_its_value_attached() {
    allowed(
        &["env --c=/tmp/x rm -rf *", "env --un=X ls", "env --arg=x ls"],
        false,
    );
    denied(&["env --c=/ rm -rf *", "env --un=X rm -rf /"], false);
}
