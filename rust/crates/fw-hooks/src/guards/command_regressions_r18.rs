//! Seventeenth review round: which descriptor a redirection fills, redirections after a leading
//! `<(...)`, values that `read` takes from other variables and descriptors, redirections before an
//! assignment, nested `for name do`, and abbreviated options of `sort` and `uniq`.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, coded};

const ROOT: &str = "hardline-destructive";
const REPO: &str = "self_repo_guard";
const ASKS: &str = "shell-syntax";

#[test]
fn a_group_keeps_each_descriptor_apart() {
    coded(
        REPO,
        &[
            "while :; do while read -r -u 3 f; do rm -f \"$f\"; done < <(echo ok); break; done \
             3< <(find .collab)",
            "while read -r f; do rm -f \"$f\"; done 3< <(find .collab -type f) <&3",
            "while :; do while read -r f; do rm -f \"$f\"; done <&3; done 3< <(find .collab)",
            "while :; do while read -r f; do rm -f \"$f\"; done 3< <(ls build) <&4; done \
             4< <(find .collab)",
            "{ while read -r -u 4 f; do rm -f \"$f\"; done 3< <(ls build); } 4< <(find .collab)",
            "(while read -r -u 3 f; do rm -f \"$f\"; done) 4< <(ls build) 3< <(find .collab)",
            "while read -r -u \"$fd\" f; do rm -f \"$f\"; done {fd}< <(find .collab -type f)",
            "while read -r -u 7 f; do rm -f \"$f\"; done 7< <(find .collab -type f) 8< list",
            "exec 3< <(find .collab -type f); while read -r -u 3 f; do rm -f \"$f\"; done",
            "exec < <(find .collab -type f); while read -r f; do rm -f \"$f\"; done",
        ],
        false,
    );
    allowed(
        &[
            "find .collab | while read -u 3 -r f; do rm \"$f\"; done 3< <(ls build)",
            "while read -r -u 3 f; do rm -f \"$f\"; done 3< <(ls build) < <(find .collab)",
            "while read -r f; do rm -f \"$f\"; done 3< <(find .collab) < <(ls build)",
            "while read -r f; do rm -f \"$f\"; done 3< <(find .collab) 4< <(ls build) <&4",
            "while read -r a; do while read -r b; do rm \"$b\"; done <&-; done < <(find .collab)",
            "exec 3< <(ls build); while read -r -u 3 f; do rm -f \"$f\"; done",
        ],
        false,
    );
}

#[test]
fn redirections_follow_a_leading_substitution() {
    coded(
        REPO,
        &[
            "while read -r f; do rm -f \"$f\"; done 3< <(echo ok) < <(find .collab -type f)",
            "while read -r f; do rm -f \"$f\"; done 3< <(echo ok) <<< \"$(find .collab -type f)\"",
            "while read -r f; do rm -f \"$f\"; done 3< <(echo a; echo b) < <(find .collab)",
            "while read -r f; do rm -f \"$f\"; done 3< <(ls | sort) 4< <(ls) < <(find .collab)",
            "while read -r f 3< <(echo ok) < <(find .collab -type f); do rm -f \"$f\"; done",
            "mapfile -t a 3< <(echo ok) < <(find .collab -type f); rm -f \"${a[@]}\"",
            "(while read -r f; do rm -f \"$f\"; done) 3< <(echo ok) < <(find .collab -type f)",
            "< <(find .collab -type f) mapfile -t a; rm -f \"${a[@]}\"",
            "while read -r f; do rm -f \"$f\"; done <<< \"$(echo ok; find .collab -type f)\"",
            "while read -r f; do rm -f \"$f\"; done <<< \"$(echo ok)$(find .collab -type f)\"",
            "while read -r f; do rm -f \"$f\"; done <<EOF\n$(find .collab -type f)\nEOF",
            "while read -r f; do rm -f \"$f\"; done 3< <(ls) <<-EOF\n\t$(find .collab)\n\tEOF",
            "while read -r f; do rm -f \"$f\"; done < <(case x in x) find .collab;; esac)",
        ],
        false,
    );
    coded(
        ROOT,
        &["while read -r f; do rm -f \"$f\"; done 3< <(echo ok) < <(find / -type f)"],
        false,
    );
    allowed(
        &[
            "while read -r f; do rm -f \"$f\"; done 3< <(echo ok) < <(find build -type f)",
            "while read -r f; do rm -f \"$f\"; done < <(ls build) # < <(find .collab)",
            "while read -r f; do rm -f \"$f\"; done < <(ls build); wc -l < <(find .collab)",
        ],
        false,
    );
}

#[test]
fn read_takes_values_from_variables_and_descriptors() {
    coded(
        REPO,
        &[
            "while read -r -u 3 f; do read -r g <<< \"$f\"; rm -f \"$g\"; done 3< <(find .collab)",
            "while read -r -u 3 f; do read -r g < <(echo \"$f\"); rm -f \"$g\"; done \
             3< <(find .collab)",
            "find .collab | while read -r f; do read -r g <<< \"$f\"; rm -f \"$g\"; done",
            "find .collab | while read -r f; do read -ra g <<< \"$f\"; rm -f \"${g[0]}\"; done",
            "for f in $(ls); do :; done; while read -r f; do for g in \"$f\"; do \
             while read -r h; do rm \"$h\"; done <<< \"$g\"; done; done < <(find .collab)",
            "while :; do read -r f < /dev/fd/3; rm -f \"$f\"; done 3< <(find .collab)",
            "while :; do read -r f < /proc/self/fd/3; rm -f \"$f\"; done 3< <(find .collab)",
            "while :; do read -r f < /dev/stdin; rm -f \"$f\"; done < <(find .collab)",
            "while :; do read -r f < /dev/fd/0; rm -f \"$f\"; done < <(find .collab)",
            "while read -r f; do rm -f \"$f\"; done 3< <(find .collab) < /dev/fd/3",
            "while :; do read -r f < <(head -n1); rm -f \"$f\"; done < <(find .collab)",
            "while :; do read -r f < <(head -n 1 <&3); rm -f \"$f\"; done 3< <(find .collab)",
            "while :; do read -r f < <(cat /dev/fd/3); rm -f \"$f\"; done 3< <(find .collab)",
            "while :; do read -r f <<< \"$(head -n1)\"; rm -f \"$f\"; done < <(find .collab)",
            "find .collab | while :; do read -r f < <(head -n1 | tr -d x); rm -f \"$f\"; done",
        ],
        false,
    );
    allowed(
        &[
            "while :; do read -r f < <(head -n1 list); rm -f \"$f\"; done < <(find .collab)",
            "while read -r f; do read -r g <<< \"$x\"; rm -f \"$g\"; done < <(find .collab)",
            "while read -r f; do read -r g < \"$x\"; rm -f \"$g\"; done < <(find .collab)",
            "while read -r f; do read -r g < <(ls build | head -n1); rm -f \"$g\"; done \
             < <(find .collab)",
            "while :; do read -r f < /dev/fd/3; rm -f \"$f\"; done 3< <(ls build)",
        ],
        false,
    );
}

#[test]
fn a_loop_variable_can_have_the_name_of_a_keyword() {
    coded(
        REPO,
        &[
            "find .collab | while read -r f; do >/dev/null a=(\"$f\"); rm -f \"${a[0]}\"; done",
            "find .collab | while read -r f; do 2>/dev/null g=$f; rm -f \"$g\"; done",
            "find .collab | while read -r f; do for time do g=$f; rm -f \"$g\"; done; done",
            "find .collab | while read -r f; do time for time do g=$f; rm \"$g\"; done; done",
            "find .collab | while read -r f; do for do do g=$f; rm -f \"$g\"; done; done",
            "find .collab -type f -exec sh -c 'for x do for y in \"$x\"; do : > \"$y\"; done; done' \
             _ {} +",
            "find .collab -type f -exec sh -c 'for x do for y do : > \"$y\"; done; done' _ {} +",
            "find .collab -type f -exec sh -c 'for x do for y do z=$y; : > \"$z\"; done; done' \
             _ {} +",
        ],
        false,
    );
    branches("deny", &["for time do git push --force origin main; done"]);
    allowed(
        &[
            "find .collab | while read -r f; do for time do g=build/a; rm -f \"$g\"; done; done",
            "find .collab -type f -exec sh -c 'for x do for y in a b; do : > \"$y\"; done; done' \
             _ {} +",
        ],
        false,
    );
}

#[test]
fn sort_and_uniq_take_abbreviated_options() {
    coded(
        REPO,
        &[
            "find .collab -type f | xargs -n1 uniq --ch 1 /dev/null",
            "find .collab -type f | xargs -n1 uniq --skip-f 1 /dev/null",
            "uniq --ch 1 /dev/null .collab/ref/grants.md",
            "uniq --skip-c 1 /dev/null .collab/ref/grants.md",
            "uniq --check-chars 1 /dev/null .collab/ref/grants.md",
            "uniq --count /dev/null .collab/ref/grants.md",
            "sort --temporary-directory -- -o .collab/ref/grants.md /dev/null",
            "sort --temp -- -o .collab/ref/grants.md /dev/null",
            "sort --compress-program -- -o .collab/ref/grants.md /dev/null",
            "sort --field-separator -- -o .collab/ref/grants.md /dev/null",
            "sort --key -- -o .collab/ref/grants.md /dev/null",
            "sort --buffer-size -- -o .collab/ref/grants.md /dev/null",
            "sort --batch-size -- -o .collab/ref/grants.md /dev/null",
            "sort --parallel -- -o .collab/ref/grants.md /dev/null",
            "sort --random-source -- -o .collab/ref/grants.md /dev/null",
            "sort --files0-from -- -o .collab/ref/grants.md",
            "sort --check -o .collab/ref/grants.md /dev/null",
            "sort --stable -o .collab/ref/grants.md /dev/null",
        ],
        false,
    );
    // The guard asks about these files, but it sees that nothing writes to them.
    coded(
        ASKS,
        &[
            "uniq --ch 1 .collab/ref/grants.md",
            "uniq --ch 1 .collab/ref/grants.md /tmp/x",
            "sort --key 1 -- -o .collab/ref/grants.md",
            "sort --field-separator -o .collab/ref/grants.md",
        ],
        false,
    );
}

#[test]
fn powershell_text_is_read_in_the_same_way() {
    coded(
        REPO,
        &[
            "while read -r f; do rm -f \"$f\"; done < <(find .collab -type f)",
            "while read -r f; do rm -f \"$f\"; done 3< <(echo ok) < <(find .collab -type f)",
        ],
        true,
    );
}
