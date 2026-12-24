//! Thirtieth review round: bare arithmetic in substitutions, scans that run out of work, comments
//! after PowerShell values, scripts on standard input, the indexes of arrays, the words of
//! expansions, aliases, functions, and variables that hold a command. Parser inputs only: no
//! command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, coded, denied};
use super::command_regressions_r5::branch_decision;
use super::shell::inspect;
use super::{comments, held_commands, ps_text, redirects};
use std::time::{Duration, Instant};

const DESTRUCTIVE: &str = "hardline-destructive";
const WINDOWS: &str = "hardline-windows";
const REMOVE: &str = "ri -r -fo C:\\";
const FORCED: &str = "git push --force origin main";

fn fill(templates: &[&str], command: &str) -> Vec<String> {
    templates
        .iter()
        .map(|t| t.replace("CMD", command))
        .collect()
}

fn refs(texts: &[String]) -> Vec<&str> {
    texts.iter().map(String::as_str).collect()
}

/// Every guard denies the commands in each of the templates.
fn runs(templates: &[&str]) {
    coded(DESTRUCTIVE, &refs(&fill(templates, "rm -rf /")), false);
    denied(&refs(&fill(templates, "rm -rf .collab/ref")), false);
    branches("deny", &refs(&fill(templates, FORCED)));
}

fn ps_runs(templates: &[&str]) {
    coded(WINDOWS, &refs(&fill(templates, REMOVE)), true);
    for text in fill(templates, FORCED) {
        assert_eq!(branch_decision("PowerShell", &text), "deny", "{text:?}");
    }
}

/// No guard allows the command in any of the templates, when a variable holds it.
fn held(expected: &str, templates: &[&str]) {
    branches(expected, &refs(&fill(templates, FORCED)));
    for text in fill(templates, "rm -rf /") {
        assert!(inspect(&text, None, false).is_some(), "{text:?}");
    }
}

#[test]
fn a_shift_in_a_nested_arithmetic_command_opens_no_document() {
    runs(&[
        "echo \"${a#$( (( 1 << true ))\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"$( (( 1 << true ))\n)\" ; CMD ; echo \"\ntrue\n) \"",
        "echo $( (( 1 << true ))\n) ; CMD ; echo \"\ntrue\n) \"",
        "echo \"$( for (( i=1 << 0; i<1; i++ )); do :; done\n)\" ; CMD ; echo \"\n0;\n0\n) \"",
        "echo \"${a#$( for (( i=1 << 0; i<1; i++ )); do :; done\n)}\" ; CMD ; echo \"\n0;\n) }\"",
        "echo \"$( if (( 1 << true )); then :; fi\n)\" ; CMD ; echo \"\ntrue\n) \"",
        "echo \"$( (( (1) << true ))\n)\" ; CMD ; echo \"\ntrue\n) \"",
        "echo \"$( ( (( 1 << true )) )\n)\" ; CMD ; echo \"\ntrue\n) \"",
        "echo \"$( [[ a ]] && (( 1 << true ))\n)\" ; CMD ; echo \"\ntrue\n) \"",
        "echo \"$( f() (( 1 << true ))\n)\" ; CMD ; echo \"\ntrue\n) \"",
        // Two groups are no arithmetic, so this is a document.
        "echo \"$( ((cat <<true) ); :\n)\ntrue\nCMD\n)\"",
    ]);
    allowed(
        &[
            "echo \"$( (( 1 << 3 )) && echo yes )\"",
            "(( x = 1 << 3 ))\necho \"$x\"",
            "echo \"$(for (( i=0; i<3; i++ )); do echo \"$i\"; done)\"",
        ],
        false,
    );
}

#[test]
fn a_scan_that_runs_out_of_work_is_not_allowed() {
    let blanks = " ".repeat(2500);
    for levels in [6, 12, 40] {
        let text = [
            &"(".repeat(levels),
            " : ; ",
            &blanks,
            " ; x=(a)\"b\" CMD ; ",
            &"); ".repeat(levels - 1),
            ")",
        ]
        .concat();
        for command in ["rm -rf /", "rm -rf .collab/ref"] {
            let text = text.replace("CMD", command);
            assert!(inspect(&text, None, false).is_some(), "{levels}");
        }
        let text = text.replace("CMD", FORCED);
        assert_ne!(branch_decision("Bash", &text), "allow", "{levels}");
    }
    let (_, truncated) = comments::bash("echo $((1 + 2)); (a)#b");
    assert!(!truncated);
    let start = Instant::now();
    for unit in ["((", "(( ", "( ", "$((", "((a) ", "$(( ( "] {
        let text = unit.repeat(32_768 / unit.len());
        comments::bash(&text);
    }
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn a_statement_follows_a_powershell_block() {
    ps_runs(&[
        "if(1){1} <# c #> CMD",
        "if(1){1}<##>CMD",
        "if(1){1}\u{a0}CMD",
        "if(1){1}\u{3000}CMD",
        "if(1){1} <# a #> <# b #> CMD",
        "if(1){1} <# c #>`\nCMD",
        "if(1){1}CMD",
    ]);
    assert_eq!(ps_text::split_after_blocks("if(1){1} <# c #>\nls"), None);
    allowed(
        &["if (1) { 1 } <# c #> else { 2 }", "if (1) { ls }\u{a0}ls"],
        true,
    );
}

#[test]
fn a_powershell_comment_follows_every_kind_of_value() {
    let values = [
        "$a[$b[0]].x",
        "(1).x",
        "$(1).x",
        "'a'.Length",
        "\"a\".Length",
        "$a[(0)].x",
        "$a[ 0 ].x",
        "$a[0 + 0].x",
        "'a'.Trim().Length",
        "@(1).x",
        "(1)[0]",
        "'a'[0]",
        "$a['x]'].x",
        "{a}.x",
        "@{a=1}.x",
        "(1).x.y",
        "(1)::x",
        "(1).'x'",
        "$a.x[0].y",
        "$a[$a['x']].x",
        "-p:'x'.y",
    ];
    for value in values {
        ps_runs(&[&format!("echo {value}#'\nCMD\n#'")]);
    }
    ps_runs(&["echo 'a'.Length<# '\n#>;CMD;echo <#'#>"]);
    // The `#` is a plain character here.
    for value in [
        "$a", "$env:a", "a.b", "[a]::b", "$a.b-c", "'a'.x-b", "(1).$b",
    ] {
        let text = format!("echo {value}#b");
        let comment = format!("echo {value} #b");
        assert!(!comments::powershell(&text).contains(&comment), "{text}");
    }
    allowed(
        &["echo (1).x#'x' ; ls", "$a.x=1 # done", "echo 'a'.Length"],
        true,
    );
}

#[test]
fn a_powershell_assignment_runs_its_command() {
    ps_runs(&[
        "$x=CMD",
        "$x= CMD",
        "$x+=CMD",
        "@{a=CMD}",
        "@{a= CMD;b=1}",
        "$x=if(1){CMD}",
        "$x.y=CMD",
        "$x=$y=CMD",
        "[string]$x=CMD",
        "$env:x=CMD",
        "$x=.{CMD}",
    ]);
    allowed(
        &[
            "$x=ls; echo $x",
            "$x='ri -r -fo C:\\'; echo a",
            "@{a=1;b='c'}",
            "echo a=ri",
            "$p=Get-Date",
        ],
        true,
    );
}

#[test]
fn a_shell_reads_its_script_from_standard_input_by_path() {
    runs(&[
        "bash -- /dev/stdin <<<'CMD'",
        "sh -- /dev/stdin <<<'CMD'",
        "bash -- /dev/fd/0 <<<'CMD'",
        "bash -e -- /dev/stdin <<<'CMD'",
        "bash - /dev/stdin <<<'CMD'",
        "bash /dev/stdin a <<<'CMD'",
        "bash -- /dev/stdin a <<<'CMD'",
        ". /proc/self/root/dev/stdin <<<'CMD'",
        "bash /proc/self/root/dev/stdin <<<'CMD'",
        ". /dev/std?n <<<'CMD'",
        "bash /d?v/fd/0 <<<'CMD'",
    ]);
    for path in [
        "/dev/std?n",
        "/dev/std*",
        "/dev/[r-t]tdin",
        "/d*/fd/?",
        "/proc/self/root/dev/stdin",
        "/proc/1/root/proc/self/fd/0",
        "/proc/s*/fd/0",
    ] {
        assert!(redirects::is_stdin_path(path), "{path}");
    }
    for path in [
        "/dev/null*",
        "/dev/n?ll",
        "/proc/self/root/etc",
        "/tmp/*",
        "/dev/std[",
        "*",
    ] {
        assert!(!redirects::is_stdin_path(path), "{path}");
    }
    allowed(
        &[
            "bash -- build.sh <<<'rm -rf /'",
            "bash -- build.sh /dev/stdin <<<'yes'",
        ],
        false,
    );
}

#[test]
fn an_array_index_can_hold_brackets_and_line_ends() {
    runs(&[
        "b=(0); x='a[b[0]+$(CMD)]'; ((x))",
        "b=(0); x='a[${b[0]}$(CMD)]'; ((x))",
        "x='a[0+\n$(CMD)]'; ((x))",
        "x='a[\n$(CMD)]'; ((x))",
        "x='a[\"]\"$(CMD)]'; ((x))",
        "x='a[$(true)$(CMD)]'; ((x))",
        "x='a[b[c[0]]+$(CMD)]'; ((x))",
        "x='a[$'; x+='(CMD)]'; ((x))",
        "declare x='a[$'; declare x+='(CMD)]'; ((x))",
        "x='a[$'; x+='(CMD)]'; x=1",
        "x='a[$'\"(CMD)]\"; ((x))",
    ]);
    allowed(
        &[
            "awk '{ a[$1]++ } END { for (k in a) print k, a[k] }' log.txt",
            "x='a['; x+='b]'; echo \"$x\"",
            "sed 's/[^a-z]//g' notes.txt; echo $(date)",
        ],
        false,
    );
}

#[test]
fn a_parameter_name_is_not_an_indirect_expansion() {
    for text in ["rm ${!--rf} /", "rm ${!-x} -rf /", "rm ${!:--rf} /"] {
        coded(DESTRUCTIVE, &[text], false);
    }
    branches(
        "deny",
        &["git branch ${!--D} main", "git push ${!--f} origin main"],
    );
    runs(&[
        "${a[\"[\"]:-CMD}",
        "${a['[']:-CMD}",
        "${a[\\[]:-CMD}",
        "declare -A a; ${a[\"]\"]:-CMD}",
        "${!@:-CMD}",
        "${!#:+true} CMD",
        "${!?-CMD}",
    ]);
}

#[test]
fn each_kind_of_default_word_can_be_empty() {
    runs(&[
        "${DRY:+a}${x-CMD}",
        "${DRY:+echo} ${x:-CMD}",
        "${DRY+echo} ${x-CMD}",
        "${DRY:+echo} CMD",
        "y=1; x=; ${x-a}${y:+CMD}",
        "${DRY:+echo} ${x:=CMD}",
    ]);
    allowed(
        &[
            "npm test ${CI:+--ci} ${ARGS:-}",
            "rm -rf /tmp/build${x:+-y}",
            "echo ${a:+b} ${c:-d}",
        ],
        false,
    );
}

#[test]
fn an_alias_can_expand_the_next_word() {
    let aliases = [
        "shopt -s expand_aliases; alias a='rm '; alias b='-rf /'\na b",
        "shopt -s expand_aliases; BASH_ALIASES=([a]='rm ' [b]='-rf /')\na b",
        "shopt -s expand_aliases; alias a='rm '; alias b='-rf '; alias c='/'\na b c",
    ];
    coded(DESTRUCTIVE, &aliases, false);
    branches(
        "deny",
        &["shopt -s expand_aliases; alias a='git '; alias b='push --force origin main'\na b"],
    );
    runs(&[
        "shopt -s expand_aliases; alias x='CMD'\nx alias",
        "shopt -s expand_aliases; BASH_ALIASES[x]='CMD'\nx",
        "shopt -s expand_aliases; BASH_ALIASES[\"x\"]='CMD'\nx",
        "shopt -s expand_aliases; BASH_ALIASES=([x]='CMD')\nx",
        "shopt -s expand_aliases; alias e='eval '; alias c='CMD'\ne c",
        "shopt -s expand_aliases; alias a='true; '; alias b='CMD'\na b",
    ]);
    allowed(
        &[
            "alias ll='ls -la'\nll src",
            "alias g='git '; alias s='status'\ng s",
            "alias rmtmp='rm -r /tmp/build'; alias",
            "echo ${BASH_ALIASES[ll]}",
        ],
        false,
    );
}

#[test]
fn a_function_or_exec_passes_its_input_on() {
    runs(&[
        "function f { bash; }; f <<<'CMD'",
        "function f { bash; }\nf <<<'CMD'",
        "function f () { bash; }; f <<<'CMD'",
        "f  () { bash; }; f <<<'CMD'",
        "f\t() { bash; }; f <<<'CMD'",
        "f ( ) { bash; }; f <<<'CMD'",
        "command exec <<<'CMD'\nbash",
        "x=1 exec <<<'CMD'\nbash",
        "builtin exec <<<'CMD'\nbash",
        "f() { bash; }; x=1 f <<<'CMD'",
        "f() { bash; }; ! f <<<'CMD'",
        "f() { bash; }; if f <<<'CMD'; then :; fi",
        "f() { bash; }; time f <<<'CMD'",
        "exec 3< <(echo 'CMD'); bash <&3",
        "exec 3< <(printf '%s' 'CMD'); . /dev/fd/3",
        "mapfile -c 1 {-C,'CMD;:'} a <<<x",
        "builtin printf -v PROMPT_COMMAND '%s' 'CMD'; bash -i",
    ]);
    coded(
        DESTRUCTIVE,
        &["printf -v PROMPT_COMMAND '%s %s %s' rm -rf /; bash -i"],
        false,
    );
    allowed(
        &[
            "function f { cat; }; f <<<'rm -rf /'",
            "f() { bash build.sh; }; grep x <<<'rm -rf /'",
            "exec 3< <(echo 'npm test'); bash <&3",
        ],
        false,
    );
}

#[test]
fn a_variable_holds_a_command_behind_a_wrapper() {
    held(
        "deny",
        &[
            "builtin printf -v x '%s' 'CMD'; $x",
            "command printf -v x '%s' 'CMD'; $x",
            "y=1 printf -v x '%s' 'CMD'; $x",
            "printf -v 'x[0]' '%s' 'CMD'; $x",
            "printf -v x '%*s' 1 'CMD'; $x",
            "printf -v x '%.0s%s' a 'CMD'; $x",
            "x='CMD'; builtin declare -n y=x; $y",
            "x='CMD'; command declare -n y=x; $y",
            "x='CMD'; typeset -n y=x; $y",
            "x='CMD'; declare -gn y=x; $y",
            "x[0]='CMD'; $x",
            "x[1]='CMD'; ${x[1]}",
        ],
    );
    held("ask", &["x=(a 'CMD'); ${x[1]}", "x=([1]='CMD'); ${x[1]}"]);
    for template in ["$(cat <<<'CMD')", "bash -c \"$(cat <<<'CMD')\""] {
        held("ask", &[template]);
    }
    runs(&[
        "eval \"$(cat <<<'CMD')\"",
        "eval -- \"$(cat <<<'CMD')\"",
        "eval `cat <<<'CMD'`",
        "eval \"$(printf '%s' 'CMD')\"",
    ]);
    branches(
        "allow",
        &[
            "x[0]='npm test'; $x",
            "printf -v x '%5s' 1; echo \"$x\"",
            "git commit -m \"$(cat <<'EOF'\nfix: explain git push to main\nEOF\n)\"",
        ],
    );
}

#[test]
fn printf_applies_widths_and_precisions() {
    for (words, expected) in [
        (vec!["printf", "%s-%s", "a", "b"], "a-b"),
        (vec!["printf", "%.0s%s", "a", "b"], "b"),
        (vec!["printf", "%*s", "3", "b"], "  b"),
        (vec!["printf", "%-3s|", "b"], "b  |"),
        (vec!["printf", "%*s|", "-3", "b"], "b  |"),
        (vec!["printf", "%.*s", "2", "abc"], "ab"),
        (vec!["printf", "%.2s%%", "abc"], "ab%"),
        (vec!["printf", "%c", "abc"], "a"),
        (vec!["printf", "%(%s)T%s", "-1", "b"], "b"),
        (vec!["printf", "%s ", "a", "b"], "a b "),
        (vec!["command", "-p", "printf", "%b", "a"], "a"),
        (vec!["x=1", "builtin", "echo", "-n", "a", "b"], "a b"),
    ] {
        let words: Vec<_> = words.into_iter().map(str::to_owned).collect();
        let printed = held_commands::printed(&words).map(|x| x.1);
        assert_eq!(printed.as_deref(), Some(expected), "{words:?}");
    }
    // Neither a width nor an unfinished conversion costs much.
    for format in ["%999999999s", "%", "%5", "%.", "%(", "%é"] {
        let words = ["printf", format, "a"].map(str::to_owned);
        assert!(held_commands::printed(&words).is_some_and(|x| x.1.len() < 1024));
    }
}
