//! Thirty-third review round: command substitutions of Bash 5.3, `eval --`, `BASH_ENV`, piped `read`,
//! aliases from `eval`, delimiters of `xargs`, options of other tools, commands in Git settings, and
//! arguments in variables. Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, coded, denied};
use super::command_regressions_r5::branch_decision;
use super::shell::inspect;
use super::text_readings::others;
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
fn a_brace_with_a_blank_or_a_bar_is_a_command_substitution() {
    runs(&[
        "echo ${ CMD; }",
        "echo ${| CMD; }",
        "echo \"${\tCMD; }\"",
        "echo ${\nCMD\n}",
        "x=${ CMD; }",
        "git commit -m \"${ CMD; }\"",
        "cat <<E\n${ CMD; }\nE",
        "bash -c 'echo ${ CMD; }'",
        "echo $(( ${ CMD; } ))",
    ]);
    free(&["echo ${x:-y} ${ ls; }", "echo '${ rm -rf /; }'"]);
}

#[test]
fn eval_can_have_an_end_of_its_options() {
    runs(&[
        "eval -- 'CMD'",
        "eval -- CMD",
        "builtin eval -- 'CMD'",
        "command -- eval -- 'CMD'",
        "x='CMD'; eval -- \"$x\"",
        "echo 'CMD' | eval -- bash",
        "eval -- bash <<<'CMD'",
        "eval -- eval -- 'CMD'",
    ]);
    free(&["eval -- 'ls -la'"]);
}

#[test]
fn a_start_file_can_be_the_standard_input() {
    runs(&[
        "BASH_ENV=/dev/stdin <<<'CMD' bash -c :",
        "BASH_ENV=/dev/fd/0 <<<'CMD' bash -c :",
        "BASH_ENV=/dev/stdin bash -c : <<<'CMD'",
        "export BASH_ENV=/dev/stdin; bash -c : <<<'CMD'",
        "env BASH_ENV=/dev/stdin bash -c : <<<'CMD'",
        "echo 'CMD' | BASH_ENV=/dev/stdin bash -c :",
        "ENV=/dev/stdin sh -i <<<'CMD'",
        "BASH_ENV=<(echo 'CMD') bash -c :",
    ]);
    free(&["BASH_ENV=~/.profile bash -c ls", "bash -c : <<<'rm -rf /'"]);
}

#[test]
fn a_piped_read_can_be_inside_a_group() {
    runs(&[
        "set +m; shopt -s lastpipe expand_aliases\necho 'CMD' | { true; read BASH_ALIASES[x]; }\nx",
        "set +m; shopt -s lastpipe\necho 'CMD' | { true; read PROMPT_COMMAND; }\nexport PROMPT_COMMAND; bash -i",
        "set +m; shopt -s lastpipe expand_aliases\necho 'CMD' | if true; then read BASH_ALIASES[x]; fi\nx",
        "shopt -s expand_aliases\nwhile read BASH_ALIASES[x]; do break; done <<<'CMD'\nx",
        "shopt -s expand_aliases\nf() { read BASH_ALIASES[x]; }; f <<<'CMD'\nx",
    ]);
}

#[test]
fn evaluated_text_can_define_an_alias() {
    runs(&[
        "shopt -s expand_aliases\neval 'alias x=\"CMD\"'\nx",
        "shopt -s expand_aliases\neval \"alias x='CMD'\"\nx",
        "shopt -s expand_aliases\neval -- 'BASH_ALIASES[x]=\"CMD\"'\nx",
        "shopt -s expand_aliases\nsource <(echo 'alias x=\"CMD\"')\nx",
        "shopt -s expand_aliases\n. /dev/stdin <<<'alias x=\"CMD\"'\nx",
    ]);
    free(&["shopt -s expand_aliases\neval 'alias x=\"ls -l\"'\nx"]);
}

#[test]
fn xargs_can_have_a_delimiter_and_an_open_file() {
    runs(&[
        "xargs -d, -I{} sh -c '{}' <<<'CMD,'",
        "echo 'CMD,' | xargs -d , -I{} sh -c '{}'",
        "echo 'CMD,' | xargs --delimiter=, -I{} sh -c '{}'",
        "echo 'CMD:x' | xargs -d '\\x3a' -I{} sh -c '{}'",
        "xargs -rd, sh -c '$0' <<<'CMD,'",
    ]);
    held(&["xargs -I{} sh -c '{}' <> f", "xargs sh -c < f"]);
    free(&["echo a,b | xargs -d, -n1 echo", "xargs -d '\\n' ls < f"]);
}

#[test]
fn options_of_tools_can_be_joined() {
    runs(&[
        "ssh -ToProxyCommand='CMD' h",
        "ssh -vo ProxyCommand='CMD' h",
        "ssh -4oProxyCommand='CMD' h",
        "tar -cI 'sh -c \"CMD\"' -f x.tar a",
        "tar cIf 'CMD' x.tar a",
        "tar -cf x -F 'CMD' a",
        "TAR_OPTIONS='--checkpoint=1 --checkpoint-action=exec=\"CMD\"' tar cf x a",
        "vim -nc '!CMD' f",
        "vim -es <<<'!CMD'",
    ]);
    free(&["ssh -vT -p 22 h ls", "tar -czf x.tar a", "vim -n f"]);
}

#[test]
fn scripts_of_tools_have_more_ways_to_run_a_command() {
    runs(&[
        "sed '\\@.@e CMD' f",
        "sed '/x/I e CMD' f",
        "sed 's|.*|CMD|;e' f",
        "awk 'BEGIN{system((\"CMD\"))}'",
        "awk 'BEGIN{x=\"CMD\"; system(x)}'",
        "awk 'BEGIN{print \"CMD\" | \"sh\"}'",
        "perl -e 'readpipe(\"CMD\")'",
        "perl -e 'system +\"CMD\"'",
        "perl -e 'print qx\"CMD\"'",
        "perl -e '$x=\"CMD\"; system($x)'",
        "awk.exe 'BEGIN{system(\"CMD\")}'",
        "sed.exe '1e CMD' f",
        "perl.exe -e 'system(\"CMD\")'",
    ]);
    held(&[
        "sed -f <(echo '1e CMD') f",
        "sed -f <(make_script) f",
        "awk -f <(echo 'BEGIN{system(\"CMD\")}')",
        "perl <(echo 'system(\"CMD\")')",
    ]);
    free(&[
        "awk -F= '{x=\"a\"; print x | \"sort\"}' f",
        "sed -e 's|a|b|;p' f",
        "sed -f script.sed f",
        "awk -f script.awk f",
    ]);
}

#[test]
fn git_settings_can_hold_a_command() {
    runs(&[
        "git config alias.p '!CMD'; git p",
        "git config --global alias.p '!CMD' && git p",
        "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=alias.p GIT_CONFIG_VALUE_0='!CMD' git p",
        "ZZ='!CMD' git --config-env=alias.z=ZZ z",
        "git -c core.fsmonitor='CMD' status",
        "git -c core.sshCommand='CMD' ls-remote origin",
        "git -c diff.external='CMD' diff",
        "git -c core.pager='CMD' log",
        "git -c credential.helper='!CMD' fetch",
        "git -c filter.x.clean='CMD' add .",
        "GIT_SSH_COMMAND='CMD;:' git ls-remote a:b",
        "export GIT_SSH_COMMAND='CMD'; git fetch",
        "GIT_EXTERNAL_DIFF='CMD' git diff",
        "GIT_EDITOR='CMD' git config --file zz -e",
        "GIT_PAGER='CMD' git log",
        "git -c protocol.ext.allow=always ls-remote \"ext::CMD\"",
        "git ls-remote --upload-pack='CMD' h:x",
    ]);
    free(&[
        "git -c core.pager=cat log",
        "git -c core.fsmonitor=false status",
        "GIT_PAGER=cat git log",
        "GIT_SSH_COMMAND='ssh -i key -o StrictHostKeyChecking=no' git fetch",
        "GIT_EDITOR=true git rebase --continue",
        "git -c user.name=x commit -m 'core.pager rm -rf /'",
        "git commit -m \"ext:: is off\"",
    ]);
}

#[test]
fn arguments_can_come_from_a_variable() {
    runs(&[
        "x='CMDB'; CMDA $x",
        "CMDA $(echo CMDB)",
        "f() { CMDA \"$@\"; }; f CMDB",
        "set -- CMDB; CMDA \"$@\"",
        "a=(CMDB); CMDA \"${a[@]}\"",
        "a=(CMDA); a+=(CMDB); \"${a[@]}\"",
    ]);
    for text in ["rm $x", "rm $(foo)", "f() { rm $1; }; f $x"] {
        assert!(inspect(text, None, false).is_some(), "{text:?}");
    }
    free(&[
        "rm \"$x\"",
        "rm -- $x",
        "rm -f $HOME/x",
        "x=a.txt; rm $x",
        "t=$(mktemp); rm $t",
        "for f in a b; do rm $f; done",
        "x=/; ls $x; x=/tmp/a; rm $x",
        "docker run --rm $x",
    ]);
}

#[test]
fn unknown_text_that_runs_is_not_allowed() {
    // The text is that of `git`, which the guards decode.
    held(&[
        "eval \"$(date +'CMD')\"",
        "eval \"$x\"",
        "bash -c \"$x\"",
        "sh -c \"`foo`\"",
        "while read -r l; do eval \"$l\"; done",
    ]);
    for encoded in [
        "eval \"$(base64 -d <<<Z2l0IHB1c2ggLS1mb3JjZSBvcmlnaW4gbWFpbg==)\"",
        "bash -c \"$(echo Z2l0IHB1c2ggLS1mb3JjZSBvcmlnaW4gbWFpbg== | base64 -d)\"",
    ] {
        assert_eq!(branch_decision("Bash", encoded), "deny", "{encoded:?}");
        assert!(inspect(encoded, None, false).is_some(), "{encoded:?}");
    }
    free(&[
        "MSG='git push fails'; echo \"$MSG\"",
        "for f in \"${files[@]:-}\"; do echo \"$f\"; done",
        "bash -c \"echo $x\"",
    ]);
    branches(
        "allow",
        &["MSG='fix: git push fails'; $PY note \"$MSG\"", "$PY run"],
    );
}

#[test]
fn a_command_can_have_another_name() {
    runs(&[
        "hash -p /usr/bin/CMDA zz; zz CMDB",
        "env 'BASH_FUNC_ls%%=() { CMD; }' bash -c ls",
        "declare -a 'a=([$(CMD)]=1)'",
    ]);
    held(&["paste -d ' ' <(echo CMDA) <(echo 'CMDB') | bash"]);
    free(&["hash -r", "paste -d ' ' a b"]);
}

/// Many statements with a stream change in the same few readings, not in all combinations.
#[test]
fn many_streams_are_read_together() {
    let many = [
        "a >(b);",
        "a > >(b);",
        "exec > >(b); a;",
        "xargs a <<<b;",
        "a >(b >(c));",
    ];
    for some in many {
        let some = some.repeat(12);
        let after = ["tee >(bash) <<<'CMD'", "xargs -I{} sh -c '{}' <<<'CMD'"];
        let after = after.map(|text| format!("{some} {text}"));
        runs(&after.each_ref().map(String::as_str));
        assert!(others(&some, false).texts.len() < 20, "{some:?}");
    }
    runs(&[
        "exec > >(cat); exec > >(bash); echo 'CMD'",
        "exec > >(bash); exec 2> >(cat); echo 'CMD'",
        "exec > >(exec > >(bash); cat); echo 'CMD'",
        "exec > >(bash); a >(b); echo 'CMD'",
        "echo 'CMD' | tee >(cat) >(wc) >(bash)",
        "echo 'CMD' | tee >(bash) >(cat) > >(wc)",
        "echo 'CMD' | tee >(cat | tee >(cat) >(bash))",
    ]);
    free(&[
        "echo a | tee >(wc -c) >(wc -l) > >(cat)",
        "exec > >(tee log) 2> >(tee err); make",
    ]);
    let logs = "make > >(tee log);".repeat(20);
    allowed(&[&logs], false);
}

#[test]
fn values_that_are_put_in_have_a_bounded_cost() {
    let texts = [
        "x=a;rm $x;".repeat(4000),
        "f(){ f \"$@\";};f a;".repeat(1000),
        "f(){ g;g;};g(){ h;h;};h(){ f;f;};f;".repeat(500),
        "a=(a);a+=(${a[@]});".repeat(2000),
        "${ a ".repeat(4000),
        "eval -- '".repeat(4000),
        "git -c alias.a='!git a' a;".repeat(1500),
        "awk 'BEGIN{x=\"a\";system(x)}';".repeat(1500),
        "echo a|{ read a;}|".repeat(2000),
        "'a'+".repeat(4000),
        "$alias:a='a'+'b';a;".repeat(1500),
        "sal a ('a'+'b');a;".repeat(1500),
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
