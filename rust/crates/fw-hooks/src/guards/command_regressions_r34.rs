//! Thirty-fourth review round: scripts of `sed`, `awk`, `perl`, `ruby`, `php`, and `vim` that make a
//! command, start files, options of `rm` in variables, bodies of functions, and settings of `ssh`.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, coded, denied};
use super::command_regressions_r5::branch_decision;
use super::shell::inspect;
use std::time::{Duration, Instant};

const DESTRUCTIVE: &str = "hardline-destructive";
const FORCED: &str = "git push --force origin main";
/// The longest time for one text, with room for a slow test computer.
const LIMIT: Duration = Duration::from_secs(30);

/// The templates with the command for `CMD`, or its first word for `CMDA` and the rest for `CMDB`.
fn fill(templates: &[&str], command: &str) -> Vec<String> {
    let (first, rest) = command.split_once(' ').unwrap();
    let filled = |text: &&str| {
        let text = text.replace("CMDA", first).replace("CMDB", rest);
        text.replace("CMD", command)
    };
    templates.iter().map(filled).collect()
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

/// No guard allows the commands.
fn held(templates: &[&str]) {
    for text in fill(templates, "rm -rf /") {
        assert!(inspect(&text, None, false).is_some(), "{text:?}");
    }
    for text in fill(templates, FORCED) {
        assert_ne!(branch_decision("Bash", &text), "allow", "{text:?}");
    }
}

/// No guard has a finding.
fn free(texts: &[&str]) {
    allowed(texts, false);
    branches("allow", texts);
}

#[test]
fn a_sed_script_can_have_any_mark_and_run_its_input() {
    runs(&[
        "sed 'sQ.*QCMDQe' <<<a",
        "sed 's1.*1CMD1;e' <<<a",
        "sed -e 's|.*|CMD|' -e e f",
        "sed -n '/a/{s|.*|CMD|e}' f",
        "sed '1e CMD' f",
    ]);
    held(&[
        "sed 's/x//e' <<<'xCMD'",
        "echo 'xCMD' | sed 's/x//e'",
        "sed -E 's/a|b/c/ge' f",
        "sed '/a/s/$/ b/e' f",
        "sed 's|.*|CMD|;s|a|b|;e' f",
    ]);
    free(&[
        "sed 's/a/b/' f",
        "sed -i 's/x/y/;s/e /z/' f",
        "sed -n '1,5p' f",
        "sed -i.bak -e 's/exec/run/' f",
        "sed 's/.*/date/e' f",
        "sed 's/[/]e/x/' f",
        "sed '/start/,/end/{s/a/b/;p}' f",
        "sed 'y/abc/xyz/' f",
    ]);
}

#[test]
fn a_script_can_join_the_parts_of_a_command() {
    runs(&[
        "perl -e 'system(\"CMDA\" . '\\'' CMDB'\\'')'",
        "perl -e 'system q XCMDX'",
        "perl -e 'qx qCMDq'",
        "perl -e 'system{\"CMDA\"}\"CMDA\",qw(CMDB)'",
        "perl -we '$x = \"CMDA\"; $x .= \"\"; exec \"CMD\"'",
        "perl -e '$x = \"CMDA \"; exec $x . \"CMDB\"'",
        "awk 'BEGIN{a=\"CMDA\"; b=\" CMDB\"; system(a b)}'",
        "awk -v a='CMDA' -v b='CMDB' 'BEGIN{system(a \" \" b)}'",
        "awk 'BEGIN{printf \"%s\",\"CMD\"|\"bash\"}'",
        "awk 'BEGIN{print \"CMDA\" \" CMDB\" | \"sh\"}'",
        "awk 'BEGIN{c=\"CMDA\"; c \" CMDB\" | getline}'",
        "vim -c 'call system(\"CMDA\" . \" CMDB\")'",
        "ruby -e 'system(\"CMDA\" + \" CMDB\")'",
        "ruby -e 'system(\"CMDA\" \" CMDB\")'",
        "php -r '$a = \"CMDA\"; system($a . \" CMDB\");'",
    ]);
    free(&[
        "awk '{print $1}' f",
        "awk -F'|' '{print $2}' f",
        "awk '/a|b/' f",
        "awk '{print | \"sort\"}' f",
        "awk 'NR==1 || /x/ {print $1 / $2; n++} END {print n}' f",
        "awk 'BEGIN { \"date\" | getline d; print d }'",
        "awk '{ sub(/system\\(/, \"x\"); print }' f",
        "perl -ne 'print' f",
        "perl -pi -e 's/exec/run/g' f",
        "perl -pe 's/system\\(/x(/' f",
        "perl -ne 'print if /system/' f",
        "perl -pe 's/(\\d+)/$1+1/e' f",
        "perl -e 'my %h=(system=>1); print $h{system}'",
        "perl -e 'system(\"ls\", \"-l\")'",
        "ruby -ne 'print if /exec/' f",
        "ruby -e 'puts \"a\" + \"b\"'",
        "php -r '$pdo->exec(\"select 1\");'",
        "vim -c ':%s/a/b/g' -c wq f",
        "vim -c 'exe \"normal G\"' f",
    ]);
}

#[test]
fn a_script_can_run_a_text_that_is_not_known() {
    held(&[
        "X=\"CMD\" perl -e 'system($ENV{X})'",
        "X='CMD' awk 'BEGIN{system(ENVIRON[\"X\"])}'",
        "awk 'BEGIN{f=\"system\"; @f(\"CMD\")}'",
        "perl -e 'open(F, \"$ENV{X}|\")'",
        "perl -e 'open F, \"-|\", $c'",
        "perl -e 'exec $c'",
        "perl -e 'readpipe $c'",
        "perl -e 'eval $c'",
        "awk '{system($0)}' f",
        "awk '{$1 | getline}' f",
        "awk '{print $0 | \"sh\"}' f",
        "vim -c 'call system($X)'",
        "vim -c 'exe \"!CMDA\" \"CMDB\"'",
        "ruby -e '`#{ENV[\"X\"]}`'",
        "ruby -e 'exec ENV[\"X\"]'",
        "php -r 'system(getenv(\"X\"));'",
    ]);
}

#[test]
fn a_start_file_can_be_written_by_a_builtin() {
    runs(&[
        "printf -v BASH_ENV /dev/stdin; export BASH_ENV; bash -c : <<<'CMD'",
        "printf -v BASH_ENV %s /dev/stdin; export BASH_ENV; echo 'CMD' | bash -c :",
        "read BASH_ENV <<<'/dev/stdin'; export BASH_ENV; bash -c : <<<'CMD'",
        "read -r ENV <<<'/dev/stdin'; export ENV; sh -i <<<'CMD'",
        "declare -n r=BASH_ENV; r=/dev/stdin; export BASH_ENV; bash -c : <<<'CMD'",
        "declare -n r=BASH_ENV; printf -v r /dev/stdin; export BASH_ENV; bash -c : <<<'CMD'",
        "export BASH_ENV; : ${BASH_ENV:=/dev/stdin}; bash -c : <<<'CMD'",
        "for ENV in /dev/stdin; do export ENV; sh -i <<<'CMD'; done",
    ]);
    free(&[
        "BASH_ENV=/dev/null bash -c ls",
        "read ENV <<<prod; echo $ENV",
        "for ENV in dev prod; do echo $ENV; done",
    ]);
}

#[test]
fn an_option_of_rm_can_be_in_a_variable() {
    for text in [
        "rm -$x /",
        "rm --$x /",
        "rm \"$x\" /",
        "rm \"$x\" ~",
        "rm / \"$x\"",
        "rm \"$x\" \"$HOME\"",
        "rm -$x f",
        "rm -f$x f",
    ] {
        assert!(inspect(text, None, false).is_some(), "{text:?}");
    }
    allowed(
        &[
            "rm \"$x\"",
            "rm -f \"$x\" b",
            "rm -f \"$HOME/a\" \"$x\"",
            "rm -f \"$out\" \"$dir/\"",
        ],
        false,
    );
}

#[test]
fn a_brace_can_be_on_the_next_line_and_can_have_a_value() {
    runs(&[
        "echo ${\\\n CMD; }",
        "x=${\\\n CMD; }",
        "echo ${\\\n| CMD; }",
        "${| REPLY='CMD'; }",
        "eval \"${| REPLY='CMD'; }\"",
    ]);
    held(&["eval \"${| REPLY=$(cat f); }\""]);
    free(&["echo ${\\\nx}", "echo ${| REPLY=a; }"]);
}

#[test]
fn the_body_of_a_function_can_be_any_compound_command() {
    runs(&[
        "f() (CMDA \"$@\"); f CMDB",
        "function f (\"$@\"); f CMD",
        "f() (\"$@\"); f CMD",
        "f() if true; then \"$@\"; fi; f CMD",
        "f() for i in 1; do \"$@\"; done; f CMD",
        "f() while :; do \"$@\"; done; f CMD",
        "f() until false; do \"$@\"; done; f CMD",
        "f() case x in x) \"$@\";; esac; f CMD",
        "f() [[ $(\"$@\") ]]; f CMD",
        "f() # note\n(\"$@\"); f CMD",
    ]);
    free(&[
        "f() (cd x; make); f",
        "f() (cd x && make \"$@\"); f all",
        "f() if [ -f \"$1\" ]; then cat \"$1\"; fi; f a",
        "(cd x; ls)",
    ]);
}

#[test]
fn ssh_can_read_its_settings_from_its_input() {
    runs(&[
        "ssh -F /dev/stdin h <<<'ProxyCommand CMD'",
        "ssh -F/dev/stdin h <<<'ProxyCommand=CMD'",
        "ssh -F <(echo 'ProxyCommand CMD') h",
    ]);
    held(&[
        "ssh -F <(curl x) h; : 'CMD'",
        "scp -F /dev/fd/0 a h: <<<'ProxyCommand CMD'",
    ]);
    free(&["ssh -F ~/.ssh/config h ls", "ssh -F <(echo 'User me') h ls"]);
}

#[test]
fn the_end_of_a_value_can_be_cut_off() {
    runs(&[
        "x='CMD#'; ${x%#}",
        "x='CMD##'; ${x%%##}",
        "x='CMDab'; ${x/%ab/}",
        "x='abCMD'; ${x/#ab/}",
    ]);
    free(&["x=a#b; echo ${x%#*}", "echo ${x%#}"]);
}

#[test]
fn scripts_have_a_bounded_cost() {
    let texts = [
        "perl -e 'system(\"a\".\"b\")';".repeat(1000),
        format!("perl -e '{}'", "$x=$x.$x;system($x);".repeat(1500)),
        format!("perl -e '{}'", "s/a/b/e;q(".repeat(2000)),
        format!("awk 'BEGIN{{{}}}'", "a=a a;system(a a);".repeat(1500)),
        format!(
            "awk 'BEGIN{{{}}}'",
            "x|getline;print x|\"sh\";".repeat(1500)
        ),
        format!("ruby -e '{}'", "\"#{\"".repeat(3000)),
        format!("vim -c '{}'", "exe \"a\" . ".repeat(3000)),
        format!("sed '{}'", "s/.*/ls/;e;/a/{".repeat(2000)),
        "f() (\"$@\");f f a;".repeat(1000),
        "f() if a;then \"$@\";".repeat(1000),
        "printf -v ENV a;declare -n b=ENV;".repeat(1500),
        "ssh -F <(echo a) h;".repeat(1500),
        "$a=@{b=1};Start-Process @a;".repeat(1000),
        "$function:f='a';f;".repeat(1500),
        "'a'*1024*1024+".repeat(1000),
        "[scriptblock]::((('a'))).Invoke(".repeat(1000),
    ];
    for some in texts.chunks(4) {
        std::thread::scope(|scope| {
            for text in some {
                scope.spawn(move || {
                    for ps in [false, true] {
                        let start = Instant::now();
                        let tool = if ps { "PowerShell" } else { "Bash" };
                        inspect(text, Some("/src/example"), ps);
                        branch_decision(tool, &format!("git push origin x; {text}"));
                        let taken = start.elapsed();
                        assert!(taken < LIMIT, "{taken:?} {ps}: {:?}", &text[..9]);
                    }
                });
            }
        });
    }
}
