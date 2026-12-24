//! Thirty-second review round: line continuations and glued keywords before arithmetic, values that
//! split, `BASH_ALIASES` from more commands, groups piped to a shell, extended patterns, input for
//! `xargs`, PowerShell dot calls and aliases, Git aliases, computed scripts, and commands in the
//! options of other tools. Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, branches_with, coded, denied};
use super::command_regressions_r5::branch_decision;
use super::shell::inspect;
use std::time::{Duration, Instant};

const DESTRUCTIVE: &str = "hardline-destructive";
const REMOVE: &str = "ri -r -fo C:\\";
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

/// Every guard denies the PowerShell commands in each of the templates.
fn runs_in_powershell(templates: &[&str]) {
    denied(&refs(&fill(templates, REMOVE)), true);
    branches_with("PowerShell", "deny", &refs(&fill(templates, FORCED)));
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
fn a_line_continuation_can_split_the_start_of_arithmetic() {
    runs(&[
        "(\\\n( 1 << true ))\n(true)#'\nCMD\ntrue\n#'",
        "if (\\\n( 1 << true )); then :; fi\n(true)#'\nCMD\ntrue\n#'",
        "while (\\\n( 1 << true )); do break; done\n(true)#'\nCMD\ntrue\n#'",
    ]);
    // Without the backslash the line end separates two subshells, and the document is real.
    free(&["(\n( 1 << true ))\n(true)#'\nrm -rf /\ntrue\n#'"]);
}

#[test]
fn arithmetic_follows_time_options_and_coprocess_names() {
    runs(&[
        "echo \"${a#$( time --( (( 1 << true )) )\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( coproc f1( (( 1 << true )) )\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( coproc F[1]( (( 1 << true )) )\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( coproc f_( (( 1 << true )) )\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
    ]);
}

#[test]
fn a_blank_value_leaves_the_next_word_as_the_command() {
    runs(&[
        "x=' '; if ${x:-/bin/echo} CMD; then :; fi",
        "x=' '; y=1 ${x:-/bin/echo} CMD",
        "x=' '; { ${x:-/bin/echo} CMD; }",
        "x=' '; ! ${x:=/bin/echo} CMD",
    ]);
}

#[test]
fn two_values_can_make_one_array_index() {
    runs(&[
        "y='CMD)]'; x='a[$('; [[ $x$y -eq 0 ]]",
        "x='a[$('; y='CMD)]'; [[ $x$y -eq 0 ]]",
        "y='CMD)]'; x='a[$('; z=abc; echo \"${z:$x$y}\"",
        "y='CMD)]'; x='a[$('; ((q=$x$y))",
        "y='CMD)]'; x='a[$('; echo $(( $x$y ))",
    ]);
}

#[test]
fn an_element_of_bash_aliases_can_be_extended() {
    runs(&[
        "shopt -s expand_aliases\nBASH_ALIASES=([x]='CMDA ' [x]+='CMDB')\nx",
        "shopt -s expand_aliases\nBASH_ALIASES=([x]='CMDA '); BASH_ALIASES+=([x]+='CMDB')\nx",
    ]);
}

#[test]
fn read_can_write_an_alias_or_a_prompt_command() {
    runs(&[
        "shopt -s expand_aliases\nread a BASH_ALIASES[x] <<<'echo CMD'\nx",
        "shopt -s expand_aliases\nIFS=: read a BASH_ALIASES[x] <<<'echo:CMD'\nx",
        "read a PROMPT_COMMAND <<<'echo CMD'; export PROMPT_COMMAND; bash -i",
        "IFS=: read a PROMPT_COMMAND <<<'echo:CMD'; export PROMPT_COMMAND; bash -i",
        "set +m; shopt -s lastpipe expand_aliases\necho 'CMD' | read BASH_ALIASES[x]\nx",
        "set +m; shopt -s lastpipe\necho 'CMD' | read PROMPT_COMMAND\nexport PROMPT_COMMAND; bash -i",
    ]);
}

#[test]
fn a_group_can_write_one_line_for_a_shell_in_parts() {
    runs(&[
        "( echo -n 'CMDA '; echo 'CMDB' ) | bash",
        "{ echo -n 'CMDA '; echo 'CMDB'; } | bash",
        "{ printf 'CMDA '; printf -- 'CMDB'; } | bash",
    ]);
}

#[test]
fn an_extended_pattern_can_name_standard_input() {
    runs(&[
        "shopt -s extglob\nbash /dev/std@(i)n <<<'CMD'",
        "shopt -s extglob\nbash /dev/fd/@(0) <<<'CMD'",
        "shopt -s extglob\nbash /dev/fd/+([0-0]) <<<'CMD'",
        "shopt -s extglob\nbash /dev/@(null|stdin) <<<'CMD'",
        "shopt -s extglob\n. /dev/fd/?(x)0 <<<'CMD'",
        "shopt -s extglob\nsh /dev/!(x) <<<'CMD'",
        "shopt -s extglob\n@(CMDA|x) CMDB",
    ]);
    free(&[
        "ls *.@(js|ts); cp !(a|b) out/",
        "shopt -s extglob; rm -f !(keep).tmp",
        "shopt -s extglob; git add !(x)",
        "case $x in @(a|b)) echo a;; esac",
    ]);
}

#[test]
fn a_powershell_continuation_can_come_before_the_equals_sign() {
    runs_in_powershell(&["$x `\r\n= CMD", "$x `\n= CMD"]);
}

#[test]
fn xargs_and_parallel_read_more_than_a_pipe() {
    runs(&[
        "xargs -I{} sh -c '{}' <<<'CMD'",
        "xargs -a <(echo 'CMD') -I{} sh -c '{}'",
        "echo 'CMD' | xargs env",
        "echo 'CMD' | xargs nice",
        "echo 'CMD' | xargs nohup",
        "echo 'CMD' | xargs timeout 5",
        "parallel <<<'CMD'",
        "parallel -a <(echo 'CMD')",
    ]);
    denied(&["xargs -a <(echo /) rm -rf"], false);
    held(&[
        "cat f | xargs -I{} sh -c '{}'",
        "xargs sh -c < f",
        "parallel < f",
        "parallel -a f",
    ]);
    free(&[
        "xargs -a f gzip",
        "xargs grep x < f",
        "parallel gzip < f",
        "parallel gzip ::: a b",
    ]);
}

#[test]
fn eval_can_start_the_shell_that_reads_the_input() {
    runs(&[
        "echo 'CMD' | eval bash",
        "echo 'CMD' | { eval bash; }",
        "{ eval bash; } <<<'CMD'",
        "eval 'bash' <<<'CMD'",
        "eval sh <<<'CMD'",
        "eval . /dev/stdin <<<'CMD'",
        "bash -c 'bash' <<<'CMD'",
        "bash -c 'bash /dev/fd/0' <<<'CMD'",
        "sh -ec 'cat | sh' <<<'CMD'",
    ]);
    free(&["bash -c 'grep x' <<<'rm -rf /'"]);
}

#[test]
fn an_output_substitution_can_start_the_shell() {
    runs(&[
        "echo 'CMD' > >(bash)",
        "tee >(bash) <<<'CMD'",
        "exec > >(bash); echo 'CMD'",
    ]);
    held(&["cat f > >(bash)"]);
    free(&["make > >(tee log) 2>&1", "echo a | tee >(wc -c)"]);
}

#[test]
fn powershell_dot_calls_and_aliases_are_commands() {
    runs_in_powershell(&[
        ". CMD",
        "sal zz CMDA; zz CMDB",
        "Set-Alias -Name zz -Value CMDA; zz CMDB",
        "New-Alias zz CMDA; zz CMDB",
        "si alias:zz CMDA; zz CMDB",
        "ni -Path alias: -Name zz -Value CMDA; if ($true) { zz CMDB }",
        "$alias:zz='CMDA'; zz CMDB",
        "sal a yy; sal yy CMDA; a CMDB",
        "function f { zz CMDB }; sal zz CMDA; f",
    ]);
    denied(&[". Remove-Item -Recurse -Force C:\\"], true);
    let free = [
        ". $PROFILE",
        ". \"$PSScriptRoot\\x.ps1\" -a b",
        "sal zz ls; zz -r C:\\",
        "sal a b; sal b a; a x",
        "sal np notepad; np a.txt; git push origin feature",
    ];
    allowed(&free, true);
    branches_with("PowerShell", "allow", &free);
}

#[test]
fn a_git_alias_from_the_same_line_asks() {
    branches(
        "ask",
        &[
            "git config alias.p push; git p origin main",
            "git config --global alias.p 'push --force'; git p origin main",
            "git config set alias.p push",
            "git config --add alias.x '!ls'",
            "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=alias.p GIT_CONFIG_VALUE_0=push git p origin main",
            "export GIT_CONFIG_KEY_0=alias.p; git p",
        ],
    );
    free(&[
        "git config --get alias.p",
        "git config alias.p",
        "git config --unset alias.p",
        "git config user.name x; git status",
        "echo $GIT_CONFIG_KEY_0",
    ]);
}

#[test]
fn a_script_runs_its_positional_arguments() {
    runs(&[
        "bash -c '\"$@\"' _ CMD",
        "bash -c 'CMDA \"$@\"' _ CMDB",
        "bash -c '$0 $@' CMD",
        "bash -c 'shift; \"$@\"' _ x CMD",
        "bash -c 'for c; do $c; done' _ 'CMD'",
        "bash -c 'eval \"$1\"' _ 'CMD'",
        "bash -s CMD <<<'\"$@\"'",
    ]);
    held(&["echo '\"$@\"' | bash -s CMD"]);
    free(&[
        "bash -c 'echo \"$1\"' _ 'rm -rf /'",
        "bash -c 'printf \"%s\\n\" \"$@\"' _ git push --force origin main",
        "bash -c 'git commit -m \"$1\"' _ 'a; rm -rf /'",
        "find a -type f -exec sh -c 'mv \"$1\" \"${1%.x}.y\"' _ {} \\;",
    ]);
}

#[test]
fn powershell_can_compute_the_text_that_it_runs() {
    runs_in_powershell(&[
        "iex 'CMD'.Trim()",
        "iex ('CMDA ' + 'CMDB')",
        "[scriptblock]::Create('CMD').Invoke()",
        "& ([scriptblock]::Create('CMD'))",
        "$s=[scriptblock]::Create('CMD'); & $s",
    ]);
    branches_with(
        "PowerShell",
        "deny",
        &["iex 'git push origin XX'.Replace('XX','main')"],
    );
    branches_with("PowerShell", "allow", &["iex 'git status'"]);
    allowed(&["[scriptblock]::Create('git status').Invoke()"], true);
}

#[test]
fn an_option_of_another_tool_can_run_a_command() {
    runs(&[
        "perl -e 'system(\"CMD\")'",
        "perl -e 'qx(CMD)'",
        "ruby -e '%x(CMD)'",
        "awk 'BEGIN{system(\"CMD\")}'",
        "awk 'BEGIN{\"CMD\" | getline}'",
        "awk 'BEGIN{print \"x\" | \"CMD\"}'",
        "sed '1e CMD' f",
        "sed '1eCMD' f",
        "sed --expression='1e CMD' f",
        "tar -cf /dev/null --checkpoint=1 --checkpoint-action=exec='CMD' x",
        "tar -xf a --to-command='CMD'",
        "ssh -o ProxyCommand='CMD' host",
        "rsync -e 'CMD' a b",
        "man -P 'CMD' ls",
        "vim -c ':!CMD' f",
        "vim '+!CMD' f",
        "less +'!CMD' f",
    ]);
    free(&[
        "perl -pe 's/a/`x`/' f",
        "awk -F'|' '{print $1 \"|\" $2}' f",
        "awk '{print | \"sort -k2\"}' f",
        "sed -E 's/a|b/c/ge' f",
        "sed 's/x/y/;s/e /z/' f",
        "tar -I 'zstd -19' -cf a b",
        "ssh -o ProxyCommand='ssh -W %h:%p jump' host uptime",
        "rsync -e 'ssh -p 22' a b",
        "man -P cat ls",
        "vim -c 'set nu' f",
        "less +F log",
    ]);
}

#[test]
fn the_new_scans_have_a_bounded_cost() {
    let chain: String = (0..1500)
        .map(|i| format!("sal a{i} a{};a{i} x;", i + 1))
        .collect();
    let texts = [
        "x@(a) ".repeat(4000),
        "@(a|".repeat(4000),
        "xargs a < f;".repeat(1000),
        "a > >(b);".repeat(1000),
        format!("bash -c '{}' _ {}", "$1 ".repeat(4000), "x ".repeat(4000)),
        format!("sed '{}'", "s/a".repeat(5000)),
        format!("awk '{}'", "\"a\" | ".repeat(4000)),
        format!("vim -c '{}'", "!a".repeat(4500)),
        chain,
        "iex (".repeat(4000),
        "[scriptblock]::create(".repeat(2000),
        format!("{}{}", "{".repeat(15000), "}a".repeat(15000)),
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
                        assert!(taken < LIMIT, "{taken:?} {ps}: {:?}", &text[..12]);
                    }
                });
            }
        });
    }
}
