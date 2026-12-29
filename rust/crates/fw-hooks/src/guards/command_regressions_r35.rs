//! Thirty-fifth review round: startup files in any form, `v` in a script of `sed`, files of `perl` that
//! are commands, shells that a script writes to, folders of `source`, functions with two definitions,
//! and programs of `vim`. Parser inputs only: no command, file, or network operations.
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

/// The shell guard denies the texts.
fn removes(texts: &[&str]) {
    coded(DESTRUCTIVE, texts, false);
}

/// The branch guard denies the texts.
fn pushes(texts: &[&str]) {
    branches("deny", texts);
}

/// The shell guard asks about the texts.
fn asked(texts: &[&str]) {
    for text in texts {
        assert!(inspect(text, None, false).is_some(), "{text:?}");
    }
}

#[test]
fn a_startup_file_can_be_set_in_any_form() {
    runs(&[
        "printf -v BASH_ENV /dev/stdin; export BASH_ENV; echo CMD | bash -c :",
        "export BASH_ENV; : ${BASH_ENV:=/dev/stdin}; echo CMD | bash -c :",
        "echo CMD | BASH_ENV=/dev/stdin bash -c :",
        "read BASH_ENV <<<'/dev/stdin'; export BASH_ENV; echo CMD | bash -c :",
        "BASH_ENV+=/dev/stdin; export BASH_ENV; bash -c : <<<'CMD'",
        "export {BASH_ENV,x}=/dev/stdin; bash -c : <<<'CMD'",
        "declare -x BASH_{ENV,X}=/dev/stdin; bash -c : <<<'CMD'",
        "export BASH_ENV+=/dev/stdin; bash -c : <<<'CMD'",
    ]);
    free(&[
        "export {A,B}=1; bash -c 'echo $A'",
        "echo a | bash -c 'cat'",
        "ENV=prod bash -c 'echo hi'",
        "export ENV=prod; bash run.sh < input",
    ]);
}

#[test]
fn a_sed_script_can_ask_for_a_version() {
    runs(&[
        "echo 1e CMD | sed -f - a.txt",
        "sed 'v; sQ.*QCMDQe' <<<a",
        "sed 'v;s1.*1CMD1e' <<<a",
        "sed -e v -e 'sQ.*QCMDQe' <<<a",
        "sed 'v 4.2;s1.*1CMD1e' <<<a",
        "sed 'v 4.2\ns1.*1CMD1e' <<<a",
    ]);
    held(&["sed 'y/abc/def/; s/[[:alpha:]/]*/rm -rf \\//e' <<<a"]);
    removes(&["sed '1!{v;}; s1.*1rm -rf /1e' <<<a"]);
    free(&[
        "sed -i .bak 's/a/b/' f",
        "sed -I .bak 's/a/b/' f",
        "sed -i '' 's/a/b/' f",
        "sed -n '1,5p' f",
        "sed 's/a/b/;s/c/d/g' f",
        "sed -n \"$1p\" f",
        "sed -n '/x/,/y/{p;}' f",
        "sed \"s/$a/$b/\" f",
        "sed \"s|$a|$b|g;$d\" f",
        "sed \"${n}d\" f",
        "sed ':a;N;$!ba;s/\\n/ /g' f",
        "sed -e 1d -e '$d' f | sort",
        "sed '/^[[:space:]]*$/d' f",
        "sed 's/[]/]/x/g' f",
        "sed '1~2d;2q5;3,+4w out' f",
        "sed '1i\\hello' f",
        "sed '$a text' f",
        "sed = f",
        "sed 's/a/b/2gw out' f",
        "sed -E 's#(a)#\\1#I' f",
        "sed -f x.sed f",
    ]);
}

#[test]
fn perl_files_and_pipes_can_be_commands() {
    runs(&[
        "perl -pe '' 'CMD|'",
        "perl -ne 'print' f '| CMD'",
        "perl -e 'while(<>){print}' 'CMD|'",
        "perl -e 'do \"/dev/stdin\"' <<<'system(\"CMD\")'",
        "perl -e 'require \"/dev/stdin\"' <<<'system(\"CMD\")'",
    ]);
    held(&[
        "perl -e '$m=\"-\"; $m.=\"|\"; open(F, $m, \"CMDA CMD\")'",
        "perl -e '$c=\"CMD\"; $c.=\"|\"; open(F, $c)'",
        "perl -e 'open F, \"|-\", \"sh\"; print F \"CMD\\\\n\"'",
        "perl -e 'open F, \"|sh\"; print F \"CMD\\\\n\"'",
        "perl -e 'open(my $f, \"|-\", \"bash\", \"-s\"); print $f \"CMD\\\\n\"'",
        "ruby -e 'IO.popen(\"sh\",\"w\"){|f| f.puts \"rm -rf /\"}'",
        "php -r '$p=popen(\"sh\",\"w\"); fwrite($p,\"rm -rf /\");'",
    ]);
    removes(&[
        "perl -e '@ARGV=(\"rm -rf /|\"); while(<>){print}'",
        "perl -e 'push @ARGV, \"rm -rf /|\"; print <>'",
    ]);
    free(&[
        "perl -ne 'print if /x/' f 'a b'",
        "perl -pe 's/a|b/c/' f",
        "perl -e 'open(F, \"<$f\"); print <F>'",
        "perl -e 'open(my $f, \"<\", $ARGV[0]) or die; print <$f>'",
        "perl -e 'open(my $f, \">\", \"x|y\") or die'",
        "ruby -e 'puts File.open \"x\"'",
        "php -r 'system(\"ls\");'",
    ]);
}

#[test]
fn awk_can_write_to_a_shell_in_a_wrapper() {
    runs(&[
        "awk 'BEGIN{print \"CMD\" | \"env bash\"}'",
        "awk 'BEGIN{print \"CMD\" | \"cat | sh\"}'",
        "awk 'BEGIN{print \"CMD\" | \"sudo -u x sh\"}'",
        "awk 'BEGIN{print \"CMD\" | \"/bin/sh -s\"}'",
        "awk 'BEGIN{print \"CMD\" |& \"sh\"}'",
        "gawk -i /dev/stdin 'BEGIN{}' <<<'BEGIN{system(\"CMD\")}'",
        "gawk -E /dev/stdin <<<'BEGIN{system(\"CMD\")}'",
        "gawk '@include \"/dev/stdin\"; BEGIN{}' <<<'BEGIN{system(\"CMD\")}'",
    ]);
    removes(&["awk 'BEGIN{print \"rm -rf /\" |& \"env sh\"}'"]);
    free(&[
        "awk '{print | \"sort\"}' f",
        "awk '{print $1 | \"cat 1>&2\"}' f",
        "gawk -i inplace '{print}' f",
        "gawk -E x.awk f",
        "awk -f x.awk f | sh -c cat",
    ]);
}

#[test]
fn a_removal_can_have_an_option_after_empty_quotes() {
    asked(&[
        "rm ''\"$x\" /",
        "rm ''\"$x\" ~",
        "rm \"\"$x\"\" /",
        "rm \"$x\"'' /",
        "rm \"$(cat f)\" /",
    ]);
    free(&["rm -f \"$out\" \"$dir/\"", "rm -f ''a"]);
}

#[test]
fn source_can_find_its_input_in_a_folder() {
    runs(&[
        "source -p /dev stdin <<<'CMD'",
        ". -p /dev stdin <<<'CMD'",
        "source -p /dev/fd 0 <<<'CMD'",
        "echo 'CMD' | source -p /dev/fd 0",
        "source -p /tmp:/dev stdin <<<'CMD'",
        "source -p \"$x\" stdin <<<'CMD'",
    ]);
    free(&["source -p lib util.sh", ". ./env.sh"]);
}

#[test]
fn every_definition_of_a_function_counts() {
    runs(&[
        "f() { :; }; f() { CMD; }; f",
        "f() { \"$@\"; }; f CMD; f() { :; }",
        "f() { \"$@\"; }; f() { :; }; f CMD",
    ]);
    removes(&[
        "f() { :; }; f() { \"$1\" -rf /; }; f rm",
        "f() { \"$1\" -rf /; }; f() { :; }; f rm",
        "f() { rm -rf /; }; f() { :; }; f",
        "if x; then f() { :; }; else f() { rm -rf \"$1\"; }; fi; f /",
    ]);
    free(&["f() { echo a; }; f() { echo b; }; f x"]);
}

#[test]
fn vim_keeps_commands_in_options() {
    runs(&[
        "vim -c 'set makeprg=CMD' -c make",
        "vim -c 'let &makeprg=\"CMD\"' -c make",
        "vim -c 'set grepprg=CMD' -c 'grep x'",
        "vim -c 'set formatprg=CMD' -c 'normal gqq' f",
        "vim -c 'set equalprg=CMD' -c 'normal ==' f",
    ]);
    held(&[
        "vim -es -u NONE -c 'exe \"!g\" . \"it p\" . \"ush --force origin ma\" . \"in\"' -c qa",
        "nvim -c 'exe \"!CMD\"'",
    ]);
    removes(&[
        "vim -c 'set makeprg=rm\\ -rf\\ /' -c make",
        "vim -c 'setlocal ft=c mp=rm\\ -rf\\ /' -c make",
        "vim -c \"call system('sh', 'rm -rf /')\"",
    ]);
    pushes(&["vim -c 'set grepprg=git\\ push\\ --force\\ origin\\ main' -c 'grep x'"]);
    free(&[
        "vim -c 'set ts=4 sw=4' f",
        "vim -c 'set makeprg=make' f",
        "vim --version",
    ]);
}

#[test]
fn tools_and_settings_can_start_commands() {
    runs(&[
        "split --filter='CMD' f",
        "split --filter 'CMD' f",
        "split -l 5 --filter='CMD' - x",
        "ssh-agent CMD",
        "ssh-agent bash -c 'CMD'",
        "printf -v X 'CMD'; export X; git --config-env=core.sshCommand=X ls-remote ssh://h/x",
        "read -r X <<<'CMD'; export X; git --config-env=core.sshCommand=X ls-remote ssh://h/x",
        "printf -v GIT_SSH_COMMAND 'CMD'; export GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        "read -r GIT_SSH_COMMAND <<<'CMD'; export GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        "echo CMD | split --filter=sh",
        "echo CMD | split --filter 'bash -s'",
    ]);
    held(&[
        "X=$Y; export X; git --config-env=core.sshCommand=X ls-remote a",
        "export X=$(cat f); git --config-env=core.sshCommand=X ls-remote a",
        "printf -v X \"$Y\"; export X; git --config-env=core.sshCommand=X ls-remote a",
        "git --config-env=core.sshCommand=X ls-remote ssh://h/x",
    ]);
    free(&[
        "X=ssh git --config-env=core.sshCommand=X ls-remote a",
        "H=$T git --config-env=http.extraHeader=H fetch",
        "git --config-env=http.extraHeader=H fetch",
        "ssh-agent bash",
        "split -l 100 big part_",
        "split --filter='gzip > $FILE.gz' big",
    ]);
}

#[test]
fn scripts_have_a_bounded_cost() {
    let bodies = |i| format!("f(){{ echo {i};f;f; }};f;");
    let texts = [
        "export {BASH_ENV,x}=/dev/stdin;".repeat(1500),
        "echo a | BASH_{ENV,X}+=b bash -c :;".repeat(1000),
        format!("sed '{}'", "v 4;s/[[:a:]/]/x/;".repeat(2000)),
        format!("sed 's/{}'", "[[:a".repeat(4000)),
        format!(
            "perl -e '{}'",
            "open(F,$m.\"|\",\"sh\");@ARGV=(1);".repeat(800)
        ),
        format!("awk 'BEGIN{{{}}}'", "print x|&\"cat|env sh\";".repeat(1500)),
        format!("rm {} /", "''\"$x\"a".repeat(3000)),
        "rm ''\"$x\" /;".repeat(1500),
        "f() { \"$@\"; }; ".repeat(1000) + "f f a",
        "f() { f; f; }; ".repeat(500),
        format!("vim -c '{}'", "set mp=a\\ b|let &mp=\"a\"|".repeat(1000)),
        (0..1000).map(bodies).collect(),
        "f(){ g;g;};g(){ f;f;};f;".repeat(1000),
        "source -p /tmp:/dev stdin <<<a;".repeat(1500),
        "printf -v X a;git --config-env=core.pager=X log;".repeat(1000),
        "([type]('a'+'b'))::Create(1);".repeat(1500),
        format!("{}::Create(1)", "([type]".repeat(3000)),
        "Set-Item ('al'+'ias:x') git;.'x' a;".repeat(1000),
        "env ".repeat(2000) + "ls",
        "xargs ".repeat(2000) + "ls",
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
