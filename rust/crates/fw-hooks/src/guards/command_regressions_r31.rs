//! Thirty-first review round: keywords that touch arithmetic, comments after PowerShell values,
//! several expansions of one kind, indexes that `printf -v` writes, the output of several
//! statements, pairs in `BASH_ALIASES`, bracket expressions, and keywords before a command that sets
//! a variable. Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, coded, denied};
use super::command_regressions_r5::branch_decision;
use super::shell::inspect;
use std::time::{Duration, Instant};

const DESTRUCTIVE: &str = "hardline-destructive";
const WINDOWS: &str = "hardline-windows";
const REMOVE: &str = "ri -r -fo C:\\";
const FORCED: &str = "git push --force origin main";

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

#[test]
fn a_shift_after_a_glued_keyword_opens_no_document() {
    runs(&[
        "if((1<<true)); then :; fi\n(true)#'\nCMD\ntrue\n#'",
        "for((i=1<<true;i<1;i++)); do :; done\n(true)#'\nCMD\ntrue\n#'",
        "if((1<<0)); then :; fi\n(true)#'\nCMD\n0\n#'",
        "for((i=1<<0;i<1;i++)); do :; done\n(true)#'\nCMD\n0\n#'",
        "while((1<<true)); do break; done\n(true)#'\nCMD\ntrue\n#'",
        "until((1<<true)); do :; done\n(true)#'\nCMD\ntrue\n#'",
        "if true; then((1<<true)); fi\n(true)#'\nCMD\ntrue\n#'",
        "if false; then :; else((1<<true)); fi\n(true)#'\nCMD\ntrue\n#'",
        "if false; then :; elif((1<<true)); then :; fi\n(true)#'\nCMD\ntrue\n#'",
        "while true; do((1<<true)); break; done\n(true)#'\nCMD\ntrue\n#'",
        "!((1<<true))\n(true)#'\nCMD\ntrue\n#'",
        "time((1<<true))\n(true)#'\nCMD\ntrue\n#'",
        "f()((1<<true))\n(true)#'\nCMD\ntrue\n#'",
        "true&&((1<<true))\n(true)#'\nCMD\ntrue\n#'",
        "{ ((1<<true)); }\n(true)#'\nCMD\ntrue\n#'",
        "case x in x)((1<<true));; esac\n(true)#'\nCMD\ntrue\n#'",
        "f(){((1<<true));}\n(true)#'\nCMD\ntrue\n#'",
        "for((;;))do((1<<true));break;done\n(true)#'\nCMD\ntrue\n#'",
        "coproc((1<<true))\n(true)#'\nCMD\ntrue\n#'",
        "{((1<<true));}\n(true)#'\nCMD\ntrue\n#'",
        "if ! ((1<<true)); then :; fi\n(true)#'\nCMD\ntrue\n#'",
        "while((0<<true)); do :; done\n(true)#'\nCMD\ntrue\n#'",
    ]);
    allowed(
        &[
            "(( x = 1 << 3 )); echo \"$x\"",
            "if ((1 << 3)); then echo a; fi",
            "for ((i = 1 << 2; i > 0; i--)); do echo \"$i\"; done",
            "while((x << 2 < 9)); do x=9; done",
        ],
        false,
    );
}

#[test]
fn a_group_after_a_glued_keyword_can_hold_arithmetic() {
    runs(&[
        "echo \"${a#$( if( (( 1 << true )) ); then :; fi\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( !( (( 1 << true )) )\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( while( (( 1 << true )) ); do break; done\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( if true; then( (( 1 << true )) ); fi\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( if false; then :; elif( (( 1 << true )) ); then :; fi\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( if false; then :; else( (( 1 << true )) ); fi\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( while true; do( (( 1 << true )) ); break; done\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( until( (( 1 << true )) ); do :; done\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( time( (( 1 << true )) )\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( if((1 << true)); then :; fi\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( if( if( (( 1 << true )) ); then :; fi ); then :; fi\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( f()( (( 1 << true )) )\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"$( if( (( 1 << true )) ); then :; fi\n)\" ; CMD ; echo \"\ntrue\n) \"",
        "echo \"${a#$( {( (( 1 << true )) );}\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"${a#$( coproc( (( 1 << true )) )\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
        "echo \"$( case x in x)( (( 1 << true )) );; esac\n)\" ; CMD ; echo \"\ntrue\n) \"",
        "echo \"${a#$( time -p( (( 1 << true )) )\n)}\" ; CMD ; echo \"\ntrue\n) }\"",
    ]);
    allowed(
        &[
            "echo \"$(if (true); then echo a; fi)\"",
            "echo \"$(if((1 << 2)); then echo a; fi)\"",
        ],
        false,
    );
}

#[test]
fn a_command_follows_a_comment_or_return_in_powershell() {
    let templates = [
        "$x = <# c #> CMD",
        "$x=<# c #>CMD",
        "$x =<# c #> CMD",
        "@{a=<# c #>CMD}",
        "@{a = <# c #> CMD}",
        "$x = `\nCMD",
        "$x =`\r\nCMD",
        "$x = <# a #> <# b #>`\nCMD",
        "$x = <# '\n#> CMD",
        "$x += <# c #> CMD",
        "return CMD",
        "throw CMD",
        "exit CMD",
        "function f { return CMD }; f",
        "&{ return CMD }",
        "&{return <# c #> CMD}",
        "&{Return CMD}",
        "if(1){return CMD}",
        "&{ throw CMD }",
        "&{ exit CMD }",
        "&{return(CMD)}",
        "&{ return `\nCMD }",
        "$x=<# c #>(CMD)",
        "$x = <# c #> &{CMD}",
        "&{return $(CMD)}",
        "trap { CMD }; throw 1",
        "try { throw 1 } catch { return CMD }",
        "$x = if (1) <# c #> { CMD }",
    ];
    coded(WINDOWS, &refs(&fill(&templates, REMOVE)), true);
    for text in fill(&templates, FORCED) {
        assert_eq!(branch_decision("PowerShell", &text), "deny", "{text:?}");
    }
    allowed(
        &[
            "$x=<# c #> 1",
            "function f { return 1 }; f",
            "function f { return $x }",
            "exit 0",
            "return",
            "throw 'rm -rf /'",
        ],
        true,
    );
    allowed(
        &["f() { return 1; }; f", "ls; exit $rc", "ls || exit 1"],
        false,
    );
}

#[test]
fn each_expansion_alone_can_give_the_command() {
    runs(&[
        "${x:+a}${HOME:+CMD}",
        "A=1; ${B:+echo }${A:+CMD}",
        "x=; ${x-a}${y-CMD}",
        "A=1; ${A:+CMDA}${B:+x} CMDB",
        "A=1; ${B:+a}${C:+b}${A:+CMD}",
        "A=1; ${B:+a}${C:+b}${D:+c}${A:+CMD}",
        "A=1; ${B:+a}${C:+b}${D:+c}${E:+d}${A:+CMD}",
        "A=1; ${A:+${B:+echo }${A:+CMD}}",
        "A=1; ${B:+x}${A:+${B:+echo }${A:+CMD}}",
        "x=; ${x-a}${x-b}${y-CMDA}${x-c} CMDB",
        "x=; ${x-echo} ${y:-CMD}",
        "A=1; true; ${B:+echo }${A:+CMD}",
        "A=1; bash -c \"${B:+echo }${A:+CMD}\"",
        "A=1; bash <<E\n${B:+echo }${A:+CMD}\nE",
        "A=1; echo $(${B:+echo }${A:+CMD})",
        "A=1; ${B:+echo }${A:+CMDA} ${A:+CMDB}",
        "A=1; ${A:+CMDA} ${B:+x} ${A:+CMDB}",
        "x=; ${x=a}${y=CMD}",
        "A=1; \"${B:+echo }\"${A:+CMD}",
        "A=1; y=A; ${B:+echo }${!y:+CMD}",
        "A=(1); ${B:+echo }${A[0]:+CMD}",
        "A=1; ${B:+echo }\\\n${A:+CMD}",
        "A=1; ${B:+a}${C:+b}${D:+c}${E:+d}${F:+e}${A:+CMDA}${B:+g} CMDB",
        "A=1; 2>&1 ${B:+echo }${A:+CMD}",
        "A=1; ${B:+echo } 2>&1 ${A:+CMD}",
        "A=1; ${B:+x} ${A:+CMDA} ${C:+y} ${A:+CMDB}",
        "A=1; ${B:+echo;}${A:+CMD}",
        "${x:+echo }${y-CMD}",
        "A=1; ${x:=}${A:+CMD}",
        "A=1; eval ${B:+echo }${A:+CMD}",
        "A=1; ${B:+'echo'}${A:+'CMDA'} CMDB",
        "set -- 1; ${2:+echo }${1:+CMD}",
        "set -- 1; ${2:+echo }${@:+CMD}",
    ]);
    allowed(
        &[
            "echo ${A:+a}${B:+b} c",
            "ls ${A:-a} ${B:-b}",
            "git push \"${r:-origin}\" \"${b:-feature}\"",
            "cargo test ${CI:+--locked} ${VERBOSE:+-v}",
        ],
        false,
    );
}

#[test]
fn an_index_from_printf_or_with_escaped_quotes_runs() {
    runs(&[
        "declare -A a; x=\"a['\\\\'']'\"'$(CMD)]'; ((x))",
        "declare -A a; x='a['\"'\\\\'\"']'\"'$(CMD)]\"; ((x))",
        "printf -v x '%s%s' 'a[$' '(CMD)]'; ((x))",
        "printf -v x 'a[$(%s)]' 'CMD'; ((x))",
        "builtin printf -v x '%s%s' 'a[$' '(CMD)]'; ((x))",
        "printf -vx '%s%s' 'a[$' '(CMD)]'; ((x))",
        "printf -v x 'a[$'; x+='(CMD)]'; ((x))",
        "x='a[$'; printf -v x '%s(CMD)]' \"$x\"; ((x))",
        "if printf -v x 'a[$(%s)]' 'CMD'; then ((x)); fi",
        "x=a[\\$; x=$x\\(CMD\\)]; ((x))",
        "declare x='a[$'; declare x+='(CMD)]'; ((x))",
        "printf -v x '%s' 'a[$'; printf -v y '%s(CMD)]' $x; ((y))",
        "x='a[$('; y='CMD)]'; z=$x$y; ((z))",
        "x='a[$('; y='CMD)]'; let \"$x$y\"",
        "printf -v x '%s%s' 'a[`' 'CMD`]'; ((x))",
        "x='a['\"\\\\\"'$(CMD)]'; ((x))",
        "time printf -v x 'a[$(%s)]' 'CMD'; ((x))",
    ]);
    allowed(
        &[
            "printf -v x '%s' 'a[1]'; echo \"$x\"",
            "printf -v line '%s-%s' a b",
        ],
        false,
    );
}

#[test]
fn a_substitution_with_several_statements_gives_commands() {
    runs(&[
        "exec 3< <(echo 'CMD';); bash <&3",
        "eval \"$(printf '%s' 'CMD';)\"",
        "eval \"$(:; cat - <<<'CMD')\"",
        "eval \"$(/bin/cat <<<'CMD')\"",
        "eval \"$(command cat <<<'CMD')\"",
        "eval \"$(cat - <<<'CMD')\"",
        "eval \"$(:; echo 'CMD')\"",
        "eval \"$(printf 'CMDA '; printf '%s' 'CMDB')\"",
        "eval \"$({ echo 'CMD'; })\"",
        "eval \"$( (echo 'CMD') )\"",
        "eval \"$(echo 'CMD' | cat)\"",
        "eval \"true; $(cat <<<'CMD')\"",
        "eval \"$(cat <<E\nCMD\nE\n)\"",
        "eval \"$(if true; then echo 'CMD'; fi)\"",
        "exec 3< <(cat <<<'CMD'); bash <&3",
        "exec 3< <(:; echo 'CMD'); . /dev/fd/3",
        "eval \"$(tee <<<'CMD')\"",
        "eval \"$(cat /dev/stdin <<<'CMD')\"",
        "eval \"$(cat -- <<<'CMD')\"",
        "eval \"$(cat < <(echo 'CMD'))\"",
        "source -- <(echo 'CMD')",
        ". -- <(echo 'CMD')",
        "source -- <(cat <<<'CMD')",
        "source <(cat <<<'CMD')",
        ". -- <(cat <<<'CMD')",
        ". -- /dev/stdin <<<'CMD'",
        "bash -- <(echo 'CMD')",
        "bash -- <(cat <<<'CMD')",
        "source <(:; echo 'CMD')",
        "bash <(:; cat <<<'CMD')",
        "source <(echo 'CMD';)",
        "command source -- <(echo 'CMD')",
        "source -- <(printf '%s' 'CMD';)",
        "eval \"$(printf CMDA; printf ' CMDB')\"",
        "eval \"$(cat <<<'CMD'; :)\"",
        "exec 3< <(printf '%s\\n' 'CMD' | cat); bash <&3",
        "source <(cat - <<<'CMD')",
        "exec 3< <(echo \"$(echo 'CMD')\"); bash <&3",
        "eval \"$(/usr/bin/env cat <<<'CMD')\"",
        "eval \"$(\\cat <<<'CMD')\"",
        "eval $(echo CMD)",
        "eval \"$(sed '' <<<'CMD')\"",
        "eval \"$(f() { echo 'CMD'; }; f)\"",
        "bash -c \"$(echo 'CMD';)\"",
        "bash -c \"$(:; cat - <<<'CMD')\"",
        "bash <(echo 'CMD';)",
        "bash <(cat - <<<'CMD')",
        "bash <<<\"$(echo 'CMD';)\"",
        "bash <<<\"$(cat <<<'CMD')\"",
        "bash < <(:; echo 'CMD')",
        "bash < <(cat <<<'CMD')",
        "echo \"$(echo 'CMD';)\" | bash",
        "builtin source -- <(echo 'CMD')",
        "source -- /dev/fd/3 3< <(echo 'CMD')",
        "bash /dev/fd/3 3< <(echo 'CMD';)",
        "bash /dev/fd/3 3< <(cat <<<'CMD')",
        ". -- -- <(echo 'CMD')",
        "eval \"$(echo -n 'CMDA'; echo ' CMDB')\"",
        "eval \"$(exec cat <<<'CMD')\"",
        "eval -- \"$(:; echo 'CMD')\"",
        "eval \"$(cat <<<'CMD')\" 2>&1",
        "$(echo 'CMD';)",
        "$(:; cat - <<<'CMD')",
        "`:; echo 'CMD'`",
    ]);
    allowed(
        &[
            "bash -c \"git log $(echo main)\"",
            "bash -c \"echo $(echo 'rm -rf /')\"",
            "echo \"$(echo 'rm -rf /')\" | cat",
            "bash build.sh; git commit -m \"$(echo 'rm -rf / is bad')\"",
        ],
        false,
    );
}

#[test]
fn every_value_of_an_alias_counts() {
    let templates = [
        "BASH_ALIASES=(x 'CMD')\nx",
        "BASH_ALIASES=(y ls x 'CMD')\nx",
        "BASH_ALIASES+=(x 'CMD')\nx",
        "printf -v BASH_ALIASES[x] '%s' 'CMD'\nx",
        "printf -v 'BASH_ALIASES[x]' 'CMD'\nx",
        "read BASH_ALIASES[x] <<<'CMD'\nx",
        "read -r 'BASH_ALIASES[x]' <<<'CMD'\nx",
        "declare -n r=BASH_ALIASES; r[x]='CMD'\nx",
        "declare -n r=BASH_ALIASES; r=([x]='CMD')\nx",
        "declare -n r=BASH_ALIASES; printf -v r[x] 'CMD'\nx",
        "alias a=b; alias b='CMD'\na\nalias b=true",
        "alias a=b\nalias b='CMD'\na b\nalias b=true",
        "alias a='b '; alias b='CMD'\na\nalias b=true",
        "alias a='true; ' b='CMD'\na b\nalias b=true",
        "alias a=b b=c c='CMD'\na\nalias c=true",
        "alias e=bash\necho 'CMD' | e",
        "alias e=bash\ne <<<'CMD'",
        "alias e='bash -s'\necho 'CMD' | e",
        "alias p=\"echo 'CMD'\"\np | bash",
        "alias x='CMD'\neval 'x'",
        "alias x='CMD'\neval \"x\"",
        "alias x='CMD'\neval 'true; x'",
        "alias x='CMD'\neval '$(x)'",
        "alias e=bash\neval \"echo 'CMD' | e\"",
        "alias e=eval\ne 'CMD'",
        "alias x='CMD'\necho \"$(x)\"",
        "alias e=bash\nf() { e; }; f <<<'CMD'",
        "alias e=bash\n{ e; } <<<'CMD'",
        "alias e=bash\nexec 3<<<'CMD'\ne <&3",
        "BASH_ALIASES[e]=bash\necho 'CMD' | e",
        "alias c=echo\nc 'CMD' | bash",
        "declare -gA BASH_ALIASES=(x 'CMD')\nx",
        "BASH_ALIASES[\"x\"]='CMD'\nx",
        "BASH_ALIASES['x']='CMD'\nx",
        "BASH_ALIASES[x]='CMDA'; BASH_ALIASES[x]+=' CMDB'\nx",
        "alias x='CMD'\nx &",
        "alias x=bash\nx -c 'CMD'",
        "alias x=bash\nx <(echo 'CMD')",
        "alias x=bash\nx < <(echo 'CMD')",
        "alias x='CMD'\ntrap x EXIT",
        "declare -n r=BASH_ALIASES; read r[x] <<<'CMD'\nx",
        "declare -n q=BASH_ALIASES; declare -n r=q; r[x]='CMD'\nx",
        "alias e='bash <&3'\nexec 3<<<'CMD'\ne",
        "alias e=.\ne /dev/stdin <<<'CMD'",
        "alias e=eval\ne \"$(echo 'CMD')\"",
        "alias x='CMD'\necho `x`",
        "alias x='CMD'\ncat <(x)",
        "alias x='CMD'\nf() { x; }; f",
        "alias x='CMD'\nfunction f { x; }; f",
        "alias x='CMD'\ncase a in a) x;; esac",
        "alias x='CMD'\ny=$(x)",
        "alias x='CMD'\nif true; then x; fi",
        "alias a='alias b=\"CMD\"'\na\nb",
        "alias t=true a=t\nalias a='CMD'\na",
        "alias a='{ b; }' b='CMD'\na",
        "alias g=git r=rm\ng push --force origin main; r -rf /; CMD",
        "read 'BASH_ALIASES[x]' <<E\nCMD\nE\nx",
        "alias x='echo \"CMD\" | bash'\nx",
        "alias x='CMD' && eval x",
        "alias p='echo \"CMD\" |' b=bash\np b",
    ];
    let templates = templates.map(|text| ["shopt -s expand_aliases; ", text].concat());
    runs(&refs(&templates));
    allowed(
        &[
            "alias ll='ls -l'\nll",
            "alias a=b b='ls -l'\na",
            "BASH_ALIASES=(ll 'ls -l' la 'ls -a')\nll",
            "alias e=bash\necho 'ls' | e",
        ],
        false,
    );
}

#[test]
fn a_bracket_expression_can_name_standard_input() {
    runs(&[
        "bash /dev/std[[:alpha:]]n <<<'CMD'",
        "bash -- /dev/fd/[[:digit:]] <<<'CMD'",
        "bash /dev/fd/[0-0] <<<'CMD'",
        "bash /dev/fd/[!1-9] <<<'CMD'",
        "bash /dev/fd/[^1-9] <<<'CMD'",
        "bash /dev/std[![:digit:]]n <<<'CMD'",
        "bash /dev/std[!]a]n <<<'CMD'",
        "bash /dev/std[]i]n <<<'CMD'",
        ". /dev/std[[:alpha:]]n <<<'CMD'",
        "bash /dev/std[[=i=]]n <<<'CMD'",
        "bash /dev/std[[.i.]]n <<<'CMD'",
        "bash /dev/std[a[:lower:]]n <<<'CMD'",
        "bash /dev/fd/[[:digit:]] <<<'CMD'",
        "bash /proc/[[:alpha:]]elf/fd/[0-0] <<<'CMD'",
        "bash /dev/std{in,} <<<'CMD'",
        "bash /dev/{stdin,null} <<<'CMD'",
        "bash /dev/std[\\]i]n <<<'CMD'",
        "bash /dev/std[\"i\"]n <<<'CMD'",
        "bash /dev/std[!a-h]n <<<'CMD'",
        "bash /dev/[s]tdin <<<'CMD'",
        "bash /[d]ev/stdin <<<'CMD'",
        "bash /dev/[[:alpha:]]tdin <<<'CMD'",
        "bash /dev/fd/[[:digit:]-] <<<'CMD'",
        "bash /dev/std[$'i']n <<<'CMD'",
        "bash /dev/fd/0* <<<'CMD'",
        "bash < /dev/fd/[0-0] <<<'CMD'",
        "bash /dev/std['i']n <<<'CMD'",
        "bash /dev/fd/{0..0} <<<'CMD'",
        "bash /dev/fd/{0,0} <<<'CMD'",
        "bash /dev/std[^[:digit:]]n <<<'CMD'",
        "bash /dev/s[[:alpha:]][[:alpha:]][[:alpha:]]n <<<'CMD'",
        "bash /dev/[[:lower:]]* <<<'CMD'",
        "bash /???/std[[:alpha:]]n <<<'CMD'",
        "echo 'CMD' | bash /dev/std[[:alpha:]]n",
        "echo 'CMD' | bash /dev/fd/[0-0]",
        "bash 3<<<'CMD' /dev/fd/[3-3]",
    ]);
    allowed(
        &[
            "bash /dev/std[[:alpha:]]n <<<'ls'",
            "cat /dev/fd/[0-0] <<<'rm -rf /'",
            "ls file[[:digit:]].txt",
        ],
        false,
    );
}

#[test]
fn a_keyword_hides_no_command_that_sets_a_variable() {
    let templates = [
        "if printf -v x '%s' 'CMD'; then $x; fi",
        "! printf -v x '%s' 'CMD'; $x",
        "x='CMD'; if declare -n y=x; then $y; fi",
        "time printf -v x '%s' 'CMD'; $x",
        "while printf -v x '%s' 'CMD'; do $x; break; done",
        "until ! printf -v x '%s' 'CMD'; do $x; break; done",
        "if true; then printf -v x '%s' 'CMD'; $x; fi",
        "for i in 1; do printf -v x '%s' 'CMD'; $x; done",
        "{ printf -v x '%s' 'CMD'; $x; }",
        "time -p printf -v x '%s' 'CMD'; $x",
        "if false; then :; elif printf -v x '%s' 'CMD'; then $x; fi",
        "if false; then :; else printf -v x '%s' 'CMD'; $x; fi",
    ];
    held(&templates);
    branches("deny", &refs(&fill(&templates, FORCED)));
    held(&[
        "A=1; x=\"${B:+echo }${A:+CMD}\"; eval \"$x\"",
        "x='a[$('; y='CMD)]'; ((${x}${y}))",
        "eval \"$(x='CMD'; echo \"$x\")\"",
        "x=\"$(echo 'CMD';)\"; eval \"$x\"",
        "shopt -s expand_aliases; alias x='CMD'\n. <(echo x)",
        "shopt -s expand_aliases; mapfile -t a <<<'CMD'; BASH_ALIASES[x]=${a[0]}\nx",
        "n=bash; eval $n <<<'CMD'",
        "f() { bash; }; n=f; $n <<<'CMD'",
    ]);
}

#[test]
fn a_function_or_prompt_can_run_the_input() {
    runs(&[
        "f() { bash; }; eval f <<<'CMD'",
        "f() { bash; }; eval 'f' <<<'CMD'",
        "f() { bash; }; eval 'f a' <<<'CMD'",
        "f() { bash; }; eval 'true; f' <<<'CMD'",
        "eval bash <<<'CMD'",
        "eval exec <<<'CMD'\nbash",
        "f() { bash; }; command eval f <<<'CMD'",
        "eval '{ bash; }' <<<'CMD'",
        "eval 'exec <<<\"CMD\"'\nbash",
        "printf -vPROMPT_COMMAND '%s' 'CMD'; bash -i",
        "printf -v PROMPT_COMMAND[0] '%s' 'CMD'; bash -i",
        "printf -v 'PROMPT_COMMAND[0]' '%s' 'CMD'; bash -i",
        "printf -vPROMPT_COMMAND[0] '%s' 'CMD'; bash -i",
        "read PROMPT_COMMAND[0] <<<'CMD'; bash -i",
        "declare -n r=PROMPT_COMMAND; r='CMD'; bash -i",
        "mapfile PROMPT_COMMAND <<<'CMD'; bash -i",
        "if printf -v PROMPT_COMMAND '%s' 'CMD'; then bash -i; fi",
        "f() { bash; }; { eval f; } <<<'CMD'",
        "f() { bash; }; eval eval f <<<'CMD'",
        "builtin eval bash <<<'CMD'",
        "f() { bash; }; eval \"f\" < <(echo 'CMD')",
        "f() { bash; }; if f <<<'CMD'; then :; fi",
        "f() { bash; }; ! f <<<'CMD'",
        "f() { bash; }; time f <<<'CMD'",
        "exec {fd}<<<'CMD'; bash <&$fd",
        "f() { . /dev/fd/3; }; f 3<<<'CMD'",
        "eval '. /dev/fd/3' 3<<<'CMD'",
        "eval 'bash <&3' 3<<<'CMD'",
        "eval 'if true; then bash; fi' <<<'CMD'",
        "f() { bash; }; f() { bash; }; y=1 f <<<'CMD'",
        "eval 'exec 3<<<\"CMD\"'\nbash <&3",
        "eval \"eval 'CMD'\"",
        "eval 'f() { CMD; }'; f",
    ]);
    allowed(
        &[
            "f() { cat; }; f <<<'rm -rf /'",
            "if printf -v x '%s' a; then echo \"$x\"; fi",
            "printf -vname '%s' 'a b'",
        ],
        false,
    );
}

#[test]
fn many_expansions_aliases_and_statements_stay_fast() {
    let start = Instant::now();
    for unit in [
        "${a:+b}",
        "${a-b} ",
        "alias a=b b=a; a; ",
        "BASH_ALIASES=(a b b a); a\n",
        "eval \"$(echo a; echo b)\"; ",
        "bash -c \"$(echo a)\" | bash; ",
        "$(echo a) ",
        "if((1<<2)); then ",
        "$( if( ",
        "bash /dev/std[[:alpha:] ",
        "printf -v x '%s[$(' $x; ",
    ] {
        inspect(&unit.repeat(8_192 / unit.len()), None, false);
    }
    assert!(start.elapsed() < Duration::from_secs(60));
}
