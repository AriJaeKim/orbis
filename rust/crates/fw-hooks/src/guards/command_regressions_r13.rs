//! Thirteenth review round: quoted words that look like parameters in PowerShell arrays, the
//! directory that a pipeline starts in, `--` before the paths of `find`, nested commands that
//! remove what `find` lists, `Start-Process` parameters, and `xargs` programs that keep `-I`.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::shell::{inspect, Finding};

fn results_in(cwd: &str, items: &[&str], ps: bool, expected: Option<&str>) {
    let wrong: Vec<String> = items
        .iter()
        .map(|text| (text, inspect(text, Some(cwd), ps).map(Finding::code)))
        .filter(|(_, got)| *got != expected)
        .map(|(text, got)| format!("{text:?}: {got:?}"))
        .collect();
    assert!(
        wrong.is_empty(),
        "expected {expected:?} (cwd={cwd}, ps={ps}):\n{}",
        wrong.join("\n")
    );
}

fn coded(code: &str, items: &[&str], ps: bool) {
    results_in("/src/example", items, ps, Some(code));
}

fn allowed(items: &[&str], ps: bool) {
    results_in("/src/example", items, ps, None);
}

fn denied(items: &[&str], ps: bool) {
    let wrong: Vec<String> = items
        .iter()
        .map(|text| (text, inspect(text, Some("/src/example"), ps)))
        .filter(|(_, got)| !got.is_some_and(Finding::is_deny))
        .map(|(text, got)| format!("{text:?}: {got:?}"))
        .collect();
    assert!(wrong.is_empty(), "not denied:\n{}", wrong.join("\n"));
}

#[test]
fn a_quoted_parameter_name_starts_an_array_of_paths() {
    denied(
        &[
            r"Remove-Item -Recurse -Force '-ea:x',C:\",
            r"rm -Recurse -Force '-ea:x',C:\",
            r"cd C:\work; Remove-Item -Recurse -Force '-ea:x',..\*",
            r"Remove-Item -Recurse -Force '-filter:x',C:\",
            r"Remove-Item -Recurse -Force '-Exclude:a',C:\",
            r"Remove-Item -Recurse -Force '-Include:a',C:\",
            r"cd C:\work; Remove-Item -Recurse -Force '-Exclude:a',..\*",
            // The quotes decide, also when the path itself looks like a name.
            r"cd C:\; Remove-Item -Recurse -Force '-Exclude:a',Windows",
            r"cd C:\; Remove-Item -Recurse -Force `-Exclude:a,Windows",
        ],
        true,
    );
    coded(
        "self_repo_guard",
        &[
            "Copy-Item -Recurse '-ea:x',other/ref .collab",
            "Copy-Item -Recurse '-Exclude:x',other/ref .collab",
            "Remove-Item -Recurse \"-Include:x\",.collab",
        ],
        true,
    );
    allowed(
        &[
            "Remove-Item -Recurse build -Exclude:a,b",
            "Remove-Item -Recurse build -Include:*.tmp,*.log",
            r"cd C:\; Remove-Item -Recurse build -Exclude:*.tmp,*.log",
        ],
        true,
    );
}

#[test]
fn a_pipeline_starts_in_the_directory_of_its_shell() {
    for (cwd, items) in [
        ("/repo/.collab/ref", ["find -type f | xargs rm"].as_slice()),
        (
            "/repo/.collab",
            &[
                "find . -type f | parallel 'rm {}'",
                "find -type f | xargs rm",
            ],
        ),
    ] {
        results_in(cwd, items, false, Some("self_repo_guard"));
    }
    coded(
        "self_repo_guard",
        &[
            "cd .collab/ref && sh -c 'find -type f | xargs rm'",
            "env -C .collab sh -c 'find -type f | xargs rm'",
        ],
        false,
    );
    results_in(
        r"C:\",
        &["gci -Recurse | Remove-Item"],
        true,
        Some("hardline-windows"),
    );
    coded(
        "hardline-windows",
        &[r"cd C:\; pwsh -c 'gci -Recurse | Remove-Item'"],
        true,
    );
    results_in(
        "/repo/.collab",
        &["find build -type f | xargs rm"],
        false,
        None,
    );
    results_in(r"C:\work", &["gci -Recurse | Remove-Item"], true, None);
    allowed(&["find -type f | xargs rm"], false);
}

#[test]
fn find_reads_paths_after_its_options() {
    coded(
        "hardline-destructive",
        &[
            "find -- / -delete",
            "find -- / -exec rm -rf {} +",
            "find -H -- / -delete",
            // BSD and macOS.
            "find -d / -delete",
            "find -xs / -delete",
            "find -f / -delete",
        ],
        false,
    );
    coded(
        "self_repo_guard",
        &[
            "find -- .collab -type f | xargs rm",
            "find -- .collab/ref -type f -exec rm {} +",
            "find -- .collab/ref -type f | xargs rm",
        ],
        false,
    );
    allowed(
        &[
            "find -- build -type f -exec rm {} +",
            "find -- .collab -name '*.md'",
        ],
        false,
    );
}

#[test]
fn nested_commands_remove_what_find_lists() {
    coded(
        "self_repo_guard",
        &[
            r#"find .collab -maxdepth 0 -exec sh -c 'find "$1" -type f -exec rm {} +' _ {} \;"#,
            r#"find .collab -maxdepth 0 -exec sh -c 'find "$1" -type f -delete' _ {} \;"#,
            r#"find .collab -type f -exec sh -c 'trap "rm \"$1\"" EXIT' _ {} \;"#,
            r#"find .collab -type f -exec sh -c 'echo "rm $1" | sh' _ {} \;"#,
            r#"find .collab -type f | parallel 'echo "$(rm {})"'"#,
            r#"find .collab -type f | sh -c 'echo "$(xargs rm)"'"#,
            "find .collab -type f | parallel 'p=rm; $p {}'",
            r#"find .collab -type f | sh -c 'while read -r f; do rm "$f"; done'"#,
            "find .collab -type f | sh -c 'p=rm; xargs $p'",
            r"find .collab -type f -exec powershell -c Remove-Item {} \;",
            r"find .collab -type f -exec cmd /c del {} \;",
        ],
        false,
    );
    allowed(
        &[
            "find .collab -exec env -S 'echo # rm' {} +",
            r#"find .collab -exec sh -c 'find "$1" -type f -exec grep -l x {} +' _ {} \;"#,
            r#"find .collab -exec sh -c 'grep "rm" "$1" | head' _ {} \;"#,
            r#"find .collab -type f | parallel 'echo "$(date)" {}'"#,
            "find .collab -type f | parallel echo rm {}",
            "find .collab -type f | sh -c 'rm -f list.tmp; cat'",
        ],
        false,
    );
}

#[test]
fn start_process_skips_every_common_parameter_value() {
    coded(
        "hardline-windows",
        &[
            r"Start-Process -infa SilentlyContinue cmd -ArgumentList '/c','rd /s /q C:\'",
            r"Start-Process -proga SilentlyContinue cmd -ArgumentList '/c','rd /s /q C:\'",
            r"Start-Process -ProgressAction:Ignore cmd -ArgumentList '/c','rd /s /q C:\'",
            r"Start-Process -ea Stop cmd -ArgumentList '/c','rd /s /q C:\'",
            r"Start-Process -fil cmd -ArgumentList '/c','rd /s /q C:\'",
        ],
        true,
    );
    allowed(&["Start-Process -infa Ignore notepad notes.txt"], true);
}

#[test]
fn xargs_can_keep_its_replacement_after_a_count() {
    denied(
        &[
            "echo / | xargs -I% -L1 sh -c 'rm -rf %'",
            "echo / | xargs -I% -n2 sh -c 'rm -rf %'",
            "echo / | xargs -I% --max-args=2 sh -c 'rm -rf %'",
            "echo .collab/ref/grants.md | xargs -I{} -L1 rm",
            "echo .collab/ref/grants.md | xargs -I{} -L1 rm {}",
            "echo / | xargs -I{} -L1 rm -rf",
            "echo .collab/ref/grants.md | xargs -J % -n2 mv % /tmp",
        ],
        false,
    );
    // `-J` always replaces, so the device is only the source of a copy.
    allowed(
        &[
            "echo build/x | xargs -I% -L1 sh -c 'cat %'",
            "echo a.txt | xargs -I{} -n2 rm {}",
            "echo /dev/sda | xargs -J % -n2 cp % backup.img",
        ],
        false,
    );
}

#[test]
fn words_that_are_no_target_are_not_written() {
    allowed(
        &[
            "rsync --list-only .collab/ref/",
            "rename 's/.collab/ref/' *.txt",
        ],
        false,
    );
    coded(
        "shell-syntax",
        &["rsync --log-file=.collab/ref/grants.md .collab/ref/"],
        false,
    );
    coded(
        "self_repo_guard",
        &[
            "rename 's/collab/x/' .collab",
            "rename 's/a/b/' .collab/ref/grants.md",
            "rsync -a other/ .collab/ref/",
        ],
        false,
    );
}
