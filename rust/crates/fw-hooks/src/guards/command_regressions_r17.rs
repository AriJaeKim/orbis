//! Sixteenth review round: descriptors that do not replace a pipe, `for name do` before other
//! compound commands and assignments, input that passes through inner loops and groups, arrays of
//! listed names, more ways to name an output, and paths of `git clean` after `--`.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, coded};

const ROOT: &str = "hardline-destructive";
const REPO: &str = "self_repo_guard";
const ASKS: &str = "shell-syntax";

#[test]
fn another_descriptor_keeps_the_pipe() {
    coded(
        REPO,
        &[
            "find .collab -type f | while read -r f 3< <(echo ok); do rm -f \"$f\"; done",
            "find .collab -type f | while read -r -u 0 f 3< <(echo ok); do rm -f \"$f\"; done",
            "find .collab -type f | { mapfile -t a 3< <(echo ok); rm -f \"${a[@]}\"; }",
            "while read -r f 3< <(echo ok); do rm -f \"$f\"; done < <(find .collab -type f)",
            "while :; do while read -r f; do rm -f \"$f\"; done 3< <(ls build); done \
             < <(find .collab -type f)",
            "while read -r -u 3 f; do rm -f \"$f\"; done 3< <(find .collab -type f)",
            "while read -ru3 f; do rm -f \"$f\"; done 3< <(find .collab -type f)",
            "while read -r f <&3; do rm -f \"$f\"; done 3< <(find .collab -type f)",
            "while :; do while read -r -u 3 f; do rm -f \"$f\"; done; done 3< <(find .collab)",
            "while :; do read -r -u 3 f < /dev/null; rm -f \"$f\"; done 3< <(find .collab)",
            "while read -r f; do read -r g <<< \"$f\"; rm -f \"$g\"; done < <(find .collab)",
            "while read -r f; do read -r g < <(echo \"$f\"); rm \"$g\"; done < <(find .collab)",
        ],
        false,
    );
    coded(
        ROOT,
        &["find / -type f | while read -r f 3< <(echo ok); do rm -f \"$f\"; done"],
        false,
    );
    allowed(
        &[
            "find .collab | while read -r a; do read -r f < <(ls build); echo \"$f\"; done",
            "find .collab | { mapfile -t a < <(ls build); rm -f \"${a[@]}\"; }",
            "while read -r f; do read -r g < list; rm -f \"$g\"; done < <(find .collab)",
            "find build | while read -r f 3< <(echo ok); do rm -f \"$f\"; done",
            "while read -r a; do while read -r -u 3 b; do rm -f \"$b\"; done 3< <(ls build); done \
             < <(find .collab -type f)",
        ],
        false,
    );
}

#[test]
fn a_loop_over_the_arguments_holds_other_compounds() {
    coded(
        REPO,
        &[
            "while read -r f; do for x do if true; then :; fi; done; rm -f \"$f\"; done \
             < <(find .collab -type f)",
            "while read -r f; do select x do while true; do :; done; done; rm -f \"$f\"; done \
             < <(find .collab -type f)",
            "while read -r f; do for x do for y do :; done; done; rm -f \"$f\"; done \
             < <(find .collab -type f)",
            "while read -r f; do for x do (true); done; rm -f \"$f\"; done \
             < <(find .collab -type f)",
            "find .collab -type f | while read -r f; do for x do g=$f; rm -f \"$g\"; done; done",
            "find .collab -type f | while read -r f; do select x do g=$f; rm -f \"$g\"; done; done",
            "while read -r f; do for x do g=$f; rm -f \"$g\"; done; done < <(find .collab -type f)",
            "find .collab | while read -r f; do for x do for y do g=$f; rm \"$g\"; done; done; done",
            "find .collab | while read -r f; do for x do for y in $f; do rm \"$y\"; done; done; done",
            "find .collab -type f -exec sh -c 'for f do g=$f; rm -f \"$g\"; done' _ {} +",
            "for x do (cd .collab && rm -rf ref); done",
            "for x do { cd .collab; rm -rf ref; }; done",
        ],
        false,
    );
    branches(
        "deny",
        &["for x do if true; then git push --force origin main; fi; done"],
    );
    allowed(
        &[
            "find .collab | while read -r f; do for f do rm -f \"$f\"; done; done",
            "find .collab | while read -r f; do for x do g=build/a; rm -f \"$g\"; done; done",
            "for x do if true; then :; fi; done; rm -f build/x",
            "find .collab | sh -c 'for x do if true; then :; fi; done'; bash build/run.sh",
        ],
        false,
    );
}

#[test]
fn arrays_collect_listed_names() {
    coded(
        REPO,
        &[
            "while read -r f; do a+=(\"$f\"); done < <(find .collab -type f); rm -f \"${a[@]}\"",
            "find .collab | { while read -r f; do a+=(\"$f\"); done; rm -f \"${a[@]}\"; }",
            "find .collab | while read -r f; do a=(\"$f\"); rm -f \"${a[0]}\"; done",
            "find .collab | while read -r f; do local -a a=(x \"$f\"); rm -f \"${a[1]}\"; done",
        ],
        false,
    );
    // The guard cannot tell that the files of the array are others, so it asks as before.
    coded(
        "windows-evasion",
        &["while read -r f; do a+=(\"$f\"); done < <(find build -type f); rm -f \"${a[@]}\""],
        false,
    );
    allowed(
        &["find .collab | while read -r f; do g=; rm -f \"$g\"; done"],
        false,
    );
}

#[test]
fn input_passes_through_inner_loops_and_groups() {
    coded(
        REPO,
        &[
            "while :; do while read -r f; do rm -f \"$f\"; done; done < <(find .collab -type f)",
            "while :; do until ! read -r f; do rm -f \"$f\"; done; done < <(find .collab -type f)",
            "while :; do while :; do while read -r f; do rm -f \"$f\"; done; done; done \
             < <(find .collab -type f)",
            "if true; then while read -r f; do rm -f \"$f\"; done; fi < <(find .collab -type f)",
            "while :; do (while read -r f; do rm -f \"$f\"; done); done < <(find .collab -type f)",
            "while :; do { while read -r f; do rm -f \"$f\"; done; }; done < <(find .collab)",
            "find .collab -type f | while :; do while read -r f; do rm -f \"$f\"; done; done",
            "find .collab -type f | while :; do read -r f; rm -f \"$f\"; done",
            "find .collab -type f | (while :; do while read -r f; do rm -f \"$f\"; done; done)",
            "{ while read -r f; do rm -f \"$f\"; done; } < <(find .collab -type f)",
            "(while read -r f; do rm -f \"$f\"; done) < <(find .collab -type f)",
        ],
        false,
    );
    allowed(
        &[
            "while read -r a; do ls build | while read -r b; do rm -f \"$b\"; done; done \
             < <(find .collab -type f)",
            "while read -r a; do ls build | (while read -r b; do rm -f \"$b\"; done); done \
             < <(find .collab -type f)",
            "while read -r a; do ls build | { while read -r b; do rm -f \"$b\"; done; }; done \
             < <(find .collab -type f)",
            "while read -r a; do ls build | if :; then while read -r b; do rm -f \"$b\"; done; fi; \
             done < <(find .collab -type f)",
            "while read -r a; do while read -r b; do rm -f \"$b\"; done < list; done \
             < <(find .collab -type f)",
            "while read -r a; do { while read -r b; do rm -f \"$b\"; done; } < list; done \
             < <(find .collab -type f)",
            "while :; do while read -r f; do rm -f \"$f\"; done; done < <(find build -type f)",
            "ls build | while read -r f; do rm -f \"$f\"; find .collab -type f; done",
        ],
        false,
    );
}

#[test]
fn outputs_have_other_names() {
    coded(
        REPO,
        &[
            "find .collab -type f | xargs -n1 uniq /dev/null",
            "find .collab -type f | xargs -n1 uniq -c /dev/null",
            "find .collab -type f | xargs -n1 uniq -f 1 /dev/null",
            "find .collab -type f | xargs -I% uniq /dev/null %",
            "find .collab -type f -exec sort -o /tmp/safe -o {} /dev/null \\;",
            "find .collab -type f -exec sort --output=/tmp/safe --output={} /dev/null \\;",
            "find .collab -type f -exec sort -t -- -o {} /dev/null \\;",
            "find .collab -type f -exec gawk -E inplace.awk {} +",
            "find .collab -type f -exec gawk --exec inplace.awk {} +",
            "find .collab -type f -exec gawk --exec=inplace.awk {} +",
            "find .collab -type f -exec gawk -l inplace -f x.awk {} +",
            "find .collab -type f -exec gawk --load=inplace -f x.awk {} +",
            "find .collab -type f -exec gawk '@load \"inplace\"; {print}' {} +",
            "find .collab -type f -exec sh -c ': > \"$PWD//$1\"' _ {} \\;",
            "find .collab -type f -exec sh -c ': > \"$PWD/.//$1\"' _ {} \\;",
            "sort -o /tmp/safe -o .collab/ref/grants.md /dev/null",
        ],
        false,
    );
    allowed(
        &[
            "find .collab -type f -exec uniq {} \\;",
            "find .collab -type f -exec uniq {} /tmp/x \\;",
            "find .collab -type f | xargs -n1 uniq -c",
            "find .collab -type f -exec sort -o /tmp/safe {} \\;",
            "find .collab -type f -exec sort -- -o {} \\;",
            "find .collab -type f -exec gawk -E report.awk {} +",
            "find .collab -type f -exec gawk -l readdir '{print}' {} +",
            "find .collab -type f -exec perl -CSDi -ne print {} +",
            "perl -CSDi -ne 'print' ~/.bashrc",
        ],
        false,
    );
    coded(
        ASKS,
        &["perl -CSDi -ne 'print' .collab/ref/grants.md"],
        false,
    );
    coded(
        REPO,
        &["perl -CSD -i -pe 's/a/b/' .collab/ref/grants.md"],
        false,
    );
}

#[test]
fn git_clean_takes_paths_after_the_options() {
    coded(
        REPO,
        &[
            "git clean -fd -- -e .collab",
            "git clean -f -- --exclude .collab/ref/grants.md",
            "git clean -fd -e keep -- .collab",
            "git clean -fd -- .collab",
            "git -C .collab clean -fd --",
        ],
        false,
    );
    allowed(
        &[
            "git clean -fd -- -e build",
            "git clean -fd -e .collab -- build",
            "git clean -nd -- -e .collab",
        ],
        false,
    );
}
