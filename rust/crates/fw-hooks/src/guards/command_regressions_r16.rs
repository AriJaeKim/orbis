//! Fifteenth review round: a starting point of `find` that looks like an option, options of
//! editors in their own case, `for name do`, names that a loop copies before its input is known,
//! other descriptors, outputs of `sort` and `uniq`, and Git options that turn each other off.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, coded, results_in};

const ROOT: &str = "hardline-destructive";
const REPO: &str = "self_repo_guard";
const ASKS: &str = "shell-syntax";

#[test]
fn every_starting_point_of_find_counts() {
    coded(
        ROOT,
        &[
            "cd /tmp && find -f build -f -a / -delete",
            "find -f build -f '!' / -delete",
            "find -f build -f -a / | xargs rm -f",
            "find -f -a -f build / -delete",
            "find -f build -f '(' -f / -delete",
        ],
        false,
    );
    coded(REPO, &["find -f build -f -a .collab -delete"], false);
    allowed(
        &[
            "find -f build -f -a src -name '*.o' -delete",
            "find -f build -f '!' dist | xargs rm -f",
        ],
        false,
    );
}

#[test]
fn editors_read_their_options_in_their_own_case() {
    coded(
        REPO,
        &[
            "sed -Ezi 's/a/b/' .collab/ref/grants.md",
            "sed -Eri 's/a/b/' .collab/ref/grants.md",
            "sed -Eni 's/a/b/' .collab/ref/grants.md",
            "sed -Esi 's/a/b/' .collab/ref/grants.md",
            "sed -Eui 's/a/b/' .collab/ref/grants.md",
            "sed -Ezi.bak 's/a/b/' .collab/ref/grants.md",
            "sed -Ei~ 's/a/b/' .collab/ref/grants.md",
            "sed -Ei_bak 's/a/b/' .collab/ref/grants.md",
            "sed -Ei 's/a/b/' .collab/ref/grants.md",
            "sed -bi 's/a/b/' .collab/ref/grants.md",
            "sed -ai 's/a/b/' .collab/ref/grants.md",
            "sed -li 's/a/b/' .collab/ref/grants.md",
            "sed -I .bak 's/a/b/' .collab/ref/grants.md",
            "sed 's/a/b/' .collab/ref/grants.md -Ei",
            "sed -e 's/a/b/' -i .collab/ref/grants.md",
            "perl -0xFFpi -e 's/a/b/' .collab/ref/grants.md",
            "perl -0777pi -e 's/a/b/' .collab/ref/grants.md",
            "perl -CSD -pi -e 's/a/b/' .collab/ref/grants.md",
            "perl -I lib -pi -e 's/a/b/' .collab/ref/grants.md",
            "ruby -I lib -pi -e '$_.upcase!' .collab/ref/grants.md",
            "gawk --inc=inplace '{print}' .collab/ref/grants.md",
            "gawk --inc inplace '{print}' .collab/ref/grants.md",
            "gawk --i=inplace '{print}' .collab/ref/grants.md",
            "gawk -i inplace '{print}' .collab/ref/grants.md",
            "gawk -iinplace '{print}' .collab/ref/grants.md",
            "gawk -bi inplace '{print}' .collab/ref/grants.md",
            "gawk -W include=inplace '{print}' .collab/ref/grants.md",
            "gawk -f inplace.awk -e '{print}' .collab/ref/grants.md",
            "gawk '@include \"inplace\"; {print}' .collab/ref/grants.md",
            "find .collab -type f -exec sed -Ezi s/a/b/ {} +",
            "find .collab -type f | xargs gawk --inc=inplace '{print}'",
        ],
        false,
    );
    coded(
        "startup-write",
        &[
            "sed -Ezi 's/a/b/' ~/.bashrc",
            "perl -0xFFpi -e 's/a/b/' ~/.bashrc",
        ],
        false,
    );
    allowed(
        &["ruby -Ilib -c ~/.bashrc", "perl -Ilib -c ~/.bashrc"],
        false,
    );
    // Other programs that name the grants file ask, also when they only read it.
    coded(
        ASKS,
        &[
            "perl -Ilib -c .collab/ref/grants.md",
            "perl -CSDi -pe 's/a/b/' .collab/ref/grants.md",
            "perl -Ilib -ne 'print if /i/' .collab/ref/grants.md",
            "perl -F: -ane 'print $F[0]' .collab/ref/grants.md",
            "perl -Fi -ane 'print $F[0]' .collab/ref/grants.md",
            "sed -n -e 's/a/b/p' .collab/ref/grants.md",
            "sed -Ee 's/a/i/' .collab/ref/grants.md",
            "sed -nf inplace.sed .collab/ref/grants.md",
            "gawk -v mode=inplace '{print}' .collab/ref/grants.md",
            "gawk -i join '{print}' .collab/ref/grants.md",
            "gawk '/inplace/' .collab/ref/grants.md",
            "gawk -f report.awk inplace.txt .collab/ref/grants.md",
        ],
        false,
    );
}

#[test]
fn a_loop_over_the_arguments_runs_its_command() {
    coded(
        REPO,
        &[
            "for f do rm -rf .collab; done",
            "for f do rm -f .collab/ref/grants.md; done",
            "for f do cd .collab && rm -rf ref; done",
            "for f do FOO=1 rm -rf .collab; done",
            "for f do if true; then rm -rf .collab; fi; done",
            "for f do sudo rm -rf .collab; done",
        ],
        false,
    );
    coded(ROOT, &["for f do rm -rf /; done"], false);
    branches(
        "deny",
        &[
            "for f do git-push --force origin main; done",
            "for f do git push --force origin main; done",
            "for f do sudo git push --force origin main; done",
            "select f do git-push --force origin main; done",
        ],
    );
    allowed(
        &[
            "for f do echo \"$f\"; done",
            "for f do rm -f \"build/$f\"; done",
            "for f in .collab do; do echo \"$f\"; done",
        ],
        false,
    );
    branches("allow", &["for f do git-push origin feature; done"]);
}

#[test]
fn copies_wait_for_the_input_of_their_loop() {
    coded(
        ROOT,
        &[
            "while read -r f; do g=$f; rm -f \"$g\"; done < <(find / -type f)",
            "while read -r f; do for g in \"$f\"; do rm -f \"$g\"; done; done < <(find / -type f)",
        ],
        false,
    );
    coded(
        REPO,
        &[
            "while read -r f; do g=$f; rm -f \"$g\"; done < <(find .collab -type f)",
            "while read -r f; do for g in \"$f\"; do rm -f \"$g\"; done; done < <(find .collab -type f)",
            "while read -r f; do g=$f; h=$g; rm -f \"$h\"; done < <(find .collab -type f)",
            "while read -r f; do local g=$f; rm -f \"$g\"; done < <(find .collab -type f)",
            "while read -r f; do declare -r g=\"$f\"; rm -f \"$g\"; done < <(find .collab -type f)",
            "while read -r f; do g=$f; if [ -f \"$g\" ]; then rm -f \"$g\"; fi; done < <(find .collab)",
            "while read -r f; do rm -f \"$f\"; f=build; done < <(find .collab -type f)",
            "while read -r f; do g+=\" $f\"; done < <(find .collab -type f); rm -f $g",
            "while read -r f; do g=$f; done < <(find .collab -type f); rm -f \"$g\"",
            "while read -r f; do a[1]=$f; a[2]=x; rm -f \"${a[1]}\"; done < <(find .collab -type f)",
            "while :; do if read -r f; then rm -f \"$f\"; else break; fi; done < <(find .collab)",
            "while read -r a; do while read -r b; do rm -f \"$a\"; done < <(ls build); done \
             < <(find .collab -type f)",
            "while read -r a; do while read -r b; do g=$a$b; rm -f \"$g\"; done < <(ls build); \
             done < <(find .collab -type f)",
        ],
        false,
    );
    allowed(
        &[
            "while read -r f; do g=$f; rm -f \"$g\"; done < <(find build -type f)",
            "while read -r f; do g=$f; g=build/x; rm -f \"$g\"; done < <(find .collab -type f)",
            "while read -r f; do g=$f; echo \"$g\"; done < <(find .collab -type f)",
            "while read -r f; do for g in build/*; do rm -f \"$g\"; done; done < <(find .collab)",
            "while read -r f; do rm -f \"$f\"; done < <(ls build); \
             while read -r f; do echo \"$f\"; done < <(find .collab -type f)",
            "while read -r a; do while read -r b; do rm -f \"$b\"; done < <(ls build); done \
             < <(find .collab -type f)",
        ],
        false,
    );
}

#[test]
fn other_descriptors_fill_variables() {
    coded(
        ROOT,
        &["mapfile -u 3 -t a 3< <(find / -type f); rm -f \"${a[@]}\""],
        false,
    );
    coded(
        REPO,
        &[
            "mapfile -u 3 -t a 3< <(find .collab -type f); rm -f \"${a[@]}\"",
            "readarray -u 3 -t a 3< <(find .collab -type f); rm -f \"${a[@]}\"",
            "read -r -u 3 f 3< <(find .collab -type f); rm -f \"$f\"",
        ],
        false,
    );
    allowed(
        &[
            "mapfile -u 3 -t a 3< <(find build -type f); rm -f \"${a[@]}\"",
            "find .collab | mapfile -u 3 -t a 3< <(find build -type f); rm -f \"${a[@]}\"",
        ],
        false,
    );
}

#[test]
fn powershell_objects_reach_the_path_of_a_write() {
    coded(
        REPO,
        &[
            "gci .collab -Recurse -File | Set-Content -ea SilentlyContinue -Value ''",
            "gci .collab -Recurse -File | Set-Content -ErrorAction SilentlyContinue -Value ''",
            "gci .collab -Recurse -File | Add-Content -ov out -Value ''",
            "gci .collab -Recurse -File | % { Copy-Item empty.txt $_.FullName -Force }",
            "gci .collab -Recurse -File | % { Copy-Item empty.txt -Destination $_.FullName -Force }",
            "gci .collab -Recurse -File | % { cp empty.txt $_.FullName -ea Stop }",
            "gci .collab -Recurse -File | % { Copy-Item -Destination $_.FullName -Path empty.txt }",
        ],
        true,
    );
    allowed(
        &[
            "gci .collab -Recurse -File | % { Copy-Item $_.FullName build -Force }",
            "gci .collab -Recurse -File | % { Copy-Item $_.FullName -Destination build }",
            "gci .collab -Recurse -File | % { Copy-Item -Destination build -Path $_.FullName }",
            "gci .collab -Recurse -File | Set-Content -ea Stop build/x -Value ''",
        ],
        true,
    );
}

#[test]
fn widths_of_ls_are_no_paths() {
    results_in(
        "/src/example/.collab",
        &[
            "ls -w 80 | xargs rm -rf",
            "ls -1w 80 | xargs rm -rf",
            "ls -T 4 | xargs rm -rf",
            "ls -I x | xargs rm -rf",
            "ls --width 80 | xargs rm -rf",
            "ls --time-style iso | xargs rm -rf",
        ],
        false,
        Some(REPO),
    );
    // On macOS, `-T` takes no value.
    coded(REPO, &["ls -T .collab | xargs rm -rf"], false);
    allowed(&["ls -w 80 build | xargs rm -f"], false);
}

#[test]
fn absolute_folders_elsewhere_hold_other_files() {
    allowed(
        &[
            "find .collab -type f | while read -r f; do rm \"/tmp/x/$f\"; done",
            "find / -type f | while read -r f; do rm \"/tmp/x/$f\"; done",
            "while read -r f; do rm \"/tmp/x/$f\"; done < <(find .collab -type f)",
        ],
        false,
    );
    coded(
        REPO,
        &[
            "find .collab -type f | while read -r f; do rm \"/src/example/$f\"; done",
            "find .collab -type f | while read -r f; do rm \"/src/example/./$f\"; done",
            "ls .collab/ref | while read -r f; do rm \"/src/example/.collab/ref/$f\"; done",
            "find .collab -type f | while read -r f; do rm \"$PWD/$f\"; done",
        ],
        false,
    );
    coded(
        ROOT,
        &[
            "ls / | while read -r f; do rm -f \"/$f\"; done",
            "ls /etc | while read -r f; do rm -f \"/etc/$f\"; done",
        ],
        false,
    );
}

#[test]
fn names_in_the_current_directory_and_outputs_are_written() {
    coded(
        REPO,
        &[
            "find .collab -type f -exec sh -c ': > \"$PWD/$1\"' _ {} \\;",
            "find .collab -type f -exec sh -c ': > \"${PWD}/$1\"' _ {} \\;",
            "find .collab -type f -exec sh -c ': > \"$(pwd)/$1\"' _ {} \\;",
            "find .collab -type f -exec sh -c ': > \"./$1\"' _ {} \\;",
            "find .collab -type f -exec sh -c ': > \"$PWD/./$1\"' _ {} \\;",
            "cd .collab && ls | while read -r f; do : > \"$PWD/$f\"; done",
            "find .collab -type f -exec sort -o {} /dev/null \\;",
            "find .collab -type f -exec sort -uo {} /dev/null \\;",
            "find .collab -type f -exec sort --output={} /dev/null \\;",
            "find .collab -type f -exec sort --output {} /dev/null \\;",
            "find .collab -type f -exec sort --out={} /dev/null \\;",
            "find .collab -type f -exec sort -k 1 /dev/null -o {} \\;",
            "find .collab -type f | xargs -n1 sort /dev/null -o",
            "find .collab -type f -exec uniq /dev/null {} \\;",
            "find .collab -type f -exec uniq -f 1 /dev/null {} \\;",
            "find .collab -type f -exec sh -c 'sort x -o \"$1\"' _ {} \\;",
            "sort -o .collab/ref/grants.md /dev/null",
            "sort /dev/null --output=.collab/ref/grants.md",
            "uniq /dev/null .collab/ref/grants.md",
        ],
        false,
    );
    allowed(
        &[
            "find .collab -type f -exec sh -c 'cat \"$PWD/$1\"' _ {} \\;",
            "find .collab -type f -exec sh -c ': > \"$PWD/$1.bak\"' _ {} \\;",
            "find .collab -type f -exec sort {} \\;",
            "find .collab -type f -exec sort -o /tmp/x {} \\;",
            "find .collab -type f -exec sort -t o {} \\;",
            "find .collab -type f -exec uniq {} \\;",
            "find .collab -type f -exec uniq -c {} \\;",
            "find .collab -type f -exec uniq {} /tmp/x \\;",
            "find .collab -type f | xargs sort -u",
        ],
        false,
    );
    coded(
        ASKS,
        &[
            "sort -u .collab/ref/grants.md",
            "sort -k 1 -o /tmp/x .collab/ref/grants.md",
            "uniq -c .collab/ref/grants.md",
            "uniq -f 1 .collab/ref/grants.md",
        ],
        false,
    );
}

#[test]
fn git_options_take_values_and_turn_each_other_off() {
    coded(
        REPO,
        &[
            "git clean -f -e -n .collab",
            "git clean -f --exclude --dry-run .collab",
            "git clean -f --exc --dry-run .collab",
            "git clean -fe -n .collab",
            "git rm --cached --no-cached .collab/ref/grants.md",
            "git rm -n --no-dry-run .collab/ref/grants.md",
            "git clean -n --no-dry-run -f .collab",
        ],
        false,
    );
    allowed(
        &[
            "git clean -f -e keep -n .collab",
            "git clean -n -e keep .collab",
            "git clean -nfe keep .collab",
            "git clean -f --exclude=keep --dry-run .collab",
            "git rm --no-cached --cached .collab/ref/grants.md",
            "git rm --dry .collab/ref/grants.md",
        ],
        false,
    );
}
