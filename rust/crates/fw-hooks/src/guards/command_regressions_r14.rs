//! Fourteenth review round: the starting points of `find`, argument lists of `Start-Process`,
//! names that `xargs` and pipes pass on, options that write files, quoted array elements that hold
//! quotes, and Git commands that run others or move a branch.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::{
    config, evaluate,
    shell::{inspect, Finding},
    unwinding, ALLOW, BRANCHES,
};
use serde_json::{json, Value};

pub(super) fn results_in(cwd: &str, items: &[&str], ps: bool, expected: Option<&str>) {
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

pub(super) fn coded(code: &str, items: &[&str], ps: bool) {
    results_in("/src/example", items, ps, Some(code));
}

pub(super) fn allowed(items: &[&str], ps: bool) {
    results_in("/src/example", items, ps, None);
}

pub(super) fn denied(items: &[&str], ps: bool) {
    let wrong: Vec<String> = items
        .iter()
        .map(|text| (text, inspect(text, Some("/src/example"), ps)))
        .filter(|(_, got)| !got.is_some_and(Finding::is_deny))
        .map(|(text, got)| format!("{text:?}: {got:?}"))
        .collect();
    assert!(
        wrong.is_empty(),
        "not denied (ps={ps}):\n{}",
        wrong.join("\n")
    );
}

/// The decision of `protected_branches` for each command.
pub(super) fn branches(expected: &str, items: &[&str]) {
    branches_with("Bash", expected, items);
}

pub(super) fn branches_with(tool: &str, expected: &str, items: &[&str]) {
    let cfg = config(
        &json!({
            "enabled": true,
            "modules": {
                (BRANCHES): {
                    "enabled": true,
                    "branches": ["main", "dev"],
                    "action": "deny",
                    "unqualified_push": "ask"
                }
            }
        }),
        BRANCHES,
    )
    .unwrap();
    let mut wrong = Vec::new();
    for command in items {
        let event = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool,
            "tool_input": { "command": command }
        });
        let got = match evaluate(BRANCHES, &cfg, &event) {
            Ok(raw) if raw == ALLOW => "allow".to_owned(),
            Ok(raw) => {
                let decision: Value = serde_json::from_str(&raw).unwrap();
                decision["hookSpecificOutput"]["permissionDecision"]
                    .as_str()
                    .unwrap_or("unknown")
                    .to_owned()
            }
            Err(_) => "ask".to_owned(),
        };
        if got != expected {
            wrong.push(format!("{command:?}: {got}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "expected {expected}:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn every_starting_point_of_find_is_read() {
    coded(
        "hardline-destructive",
        &[
            "find é; rm -rf /",
            "find /d -delete",
            "find /s -delete",
            "find /x -delete",
            "find ~d -delete",
            "find ~d / -delete",
            "find /d -delete /",
            "find / /d -delete",
            "find /etc -delete",
            "find -f / -delete",
            "find -f/ -delete",
            "find -df / -- -delete",
            "find -xf/ -delete",
            "find -f /tmp -f / -- -delete",
            "find -f / -f /tmp -- -delete",
            "find -f /tmp / -delete",
            "find -H -L / -delete",
            "find -D exec / -delete",
            "find -O3 / -delete",
            "find -- / -delete",
            "cd / && find -f. -delete",
            "cd / && find -f . -- -delete",
        ],
        false,
    );
    denied(
        &[r"cd C:\ && find . -delete", "find build ~ -delete"],
        false,
    );
    allowed(
        &[
            "find é",
            "find 日本語 -name x",
            "find é -delete",
            "cd / && find js -delete",
            "cd .collab && find ts | xargs rm",
            "find -L src -name '*.rs'",
            "find build -follow -name x -delete",
            "find . -name '*.tmp' -delete",
            "find -f build -- -delete",
        ],
        false,
    );
}

#[test]
fn a_check_that_panics_never_allows_a_call() {
    assert_eq!(unwinding(|| 1), Some(1));
    assert_eq!(
        unwinding(|| -> u8 { panic!("expected in this test") }),
        None
    );
}

#[test]
fn start_process_keeps_the_elements_of_its_argument_list() {
    coded(
        "hardline-destructive",
        &[
            "Start-Process bash -ArgumentList '-c','rm -rf /'",
            "Start-Process bash -ArgumentList '-c', 'rm -rf /'",
            "Start-Process bash -ArgumentList @('-c','rm -rf /')",
            "Start-Process bash '-c','rm -rf /'",
            "Start-Process -FilePath bash -ArgumentList '-c','rm -rf /' -NoNewWindow -Wait",
            "Start-Process -UseNewEnvironment bash -ArgumentList '-c','rm -rf /'",
            "saps -fil bash -a '-c','rm -rf /'",
            "start -fp bash -a '-c','rm -rf /'",
            "start -NoNewWindow -Wait bash -ArgumentList '-c','rm -rf /'",
        ],
        true,
    );
    denied(
        &[
            "Start-Process python3 -ArgumentList '-c','import os; os.system(\"rm -rf /\")'",
            "Start-Process cmd -ArgumentList '/c','rd /s /q C:\\'",
            "Start-Process pwsh -ArgumentList '-c','Remove-Item -Recurse -Force C:\\'",
        ],
        true,
    );
    branches(
        "deny",
        &[
            "Start-Process bash -ArgumentList '-c','git push --force origin main'",
            "Start-Process git -ArgumentList 'push','origin','main'",
            "Start-Process git -ArgumentList 'push origin main'",
        ],
    );
    allowed(
        &[
            "Start-Process bash -ArgumentList '-c','echo hello'",
            "Start-Process notepad -ArgumentList 'a.txt','b.txt'",
            "Start-Process -UseNewEnvironment cargo -ArgumentList 'test'",
            "Start-Process -en @{A='b'} cargo -ArgumentList 'test'",
        ],
        true,
    );
}

#[test]
fn start_process_runs_in_its_working_directory() {
    coded(
        "self_repo_guard",
        &[
            "Start-Process -wd .collab/ref pwsh -ArgumentList '-c','Remove-Item grants.md'",
            "Start-Process pwsh -WorkingDirectory .collab/ref -ArgumentList '-c','Remove-Item grants.md'",
            "Start-Process pwsh -WorkingDirectory:.collab/ref -ArgumentList '-c','Remove-Item grants.md'",
            "start -wd .collab/ref pwsh -a '-c','Remove-Item grants.md'",
        ],
        true,
    );
    allowed(
        &[
            "Start-Process -wd build pwsh -ArgumentList '-c','Remove-Item grants.txt'",
            "Start-Process -wd build pwsh -ArgumentList '-c','Get-ChildItem'",
        ],
        true,
    );
}

#[test]
fn xargs_gives_its_input_to_the_script_of_a_shell() {
    coded(
        "self_repo_guard",
        &[
            "echo .collab/ref/grants.md | xargs sh -c 'rm \"$1\"' _",
            "echo .collab/ref/grants.md | xargs sh -c 'rm \"$0\"'",
            "echo .collab/ref/grants.md | xargs sh -c 'rm \"$@\"' _",
            "echo .collab/ref/grants.md | xargs sh -c 'for f; do rm \"$f\"; done' _",
            "printf '%s\\0' .collab/ref/grants.md | xargs -0 sh -c 'rm \"$1\"' _",
            "cat <<< .collab/ref/grants.md | xargs sh -c 'unlink \"$1\"' _",
            "echo .collab/ref/grants.md | xargs -I{} sh -c 'rm \"$1\"' _ {}",
            "echo grants.md | (cd .collab/ref && xargs sh -c 'rm \"$1\"' _)",
        ],
        false,
    );
    coded(
        "hardline-destructive",
        &[
            "echo / | xargs sh -c 'unlink \"$1\"' _",
            "echo / | xargs sh -c 'rm -rf \"$1\"' _",
            "echo / | xargs sh -c 'rm -rf \"${1}\"' _",
            "echo / | xargs sh -c 'rm -rf $*' _",
            "printf 'build\\n/\\n' | xargs sh -c 'rm -rf \"$@\"' _",
            "echo / | xargs bash -ec 'rm -rf \"$1\"' _",
        ],
        false,
    );
    allowed(
        &[
            "echo build | xargs sh -c 'rm \"$1\"' _",
            "echo / | xargs sh -c 'ls \"$1\"' _",
            "echo .collab/ref/grants.md | xargs sh -c 'cat \"$1\"' _",
            "echo .collab/ref/grants.md | xargs cat",
        ],
        false,
    );
}

#[test]
fn listed_grants_are_not_removed() {
    coded(
        "self_repo_guard",
        &[
            "ls -d .collab/ref/* | xargs rm",
            "cd .collab/ref && ls | xargs rm",
            "rg --files .collab | xargs rm",
            "rg -l owner .collab | xargs sed -i s/a/b/",
            "fd . .collab | xargs rm -f",
            "git ls-files .collab | xargs rm",
            "find .collab -type f | while read -r f; do rm \"$f\"; done",
            "ls .collab | while read -r d; do rm -rf \".collab/$d\"; done",
            "ls .collab | while read -r d; do rm -rf \"build/../.collab/$d\"; done",
            "ls .collab/ref | while read -r f; do dd if=/dev/null of=\"$f\"; done",
            "cd .collab && ls ref | while read -r f; do rm \"ref/$f\"; done",
            "find . -name grants.md | xargs rm",
            "(ls .collab/ref/*; true) | xargs rm",
        ],
        false,
    );
    coded(
        "self_repo_guard",
        &[
            "Get-ChildItem .collab/ref | Remove-Item",
            "gci .collab -Recurse -File | ri",
            "dir .collab/ref | del",
            "ls .collab/ref | rm",
            "Get-Item .collab/ref/grants.md | Clear-Content",
            "gi .collab/ref/grants.md | clc",
            "gi .collab/ref/grants.md | mi -Destination old",
            "Resolve-Path .collab/ref/grants.md | Remove-Item",
            "rvpa .collab/ref/grants.md | ri",
            "Convert-Path .collab/ref/grants.md | Remove-Item",
            "cvpa .collab/ref/grants.md | ri",
            "gci .collab/ref | ForEach-Object { Remove-Item $_ }",
            "gci .collab/ref | % { Remove-Item $_.FullName }",
            "gci .collab/ref | xargs pwsh -c 'process { Remove-Item $_ }'",
            "gci .collab/ref | pwsh -c '$input | ForEach-Object { Remove-Item $_ }'",
            "gci .collab/ref | pwsh -c '$input | Remove-Item'",
        ],
        true,
    );
    allowed(
        &[
            "ls .collab | xargs cat",
            "ls build | xargs rm",
            "ls .collab; ls build | xargs rm",
            "(ls .collab; find build -type f | xargs rm)",
            "rg --files -g '!.collab' | xargs sed -i s/a/b/",
            "fd -E .collab tmp | xargs rm",
            "git ls-files .collab | head",
            "find .collab -type f | while read -r f; do cat \"$f\"; done",
            "find build | while read -r f; do rm \"$f\"; done",
            "ls .collab | while read -r d; do rm -rf \"build/$d\"; done",
            "ls .collab | wc -l && rm -f out.txt",
        ],
        false,
    );
    allowed(
        &[
            "Get-ChildItem .collab | Select-Object Name",
            "Get-ChildItem build | Remove-Item",
            "Get-ChildItem .collab | Out-File list.txt",
            "Get-ChildItem build -Exclude .collab | Remove-Item",
        ],
        true,
    );
}

#[test]
fn files_under_a_root_are_not_removed_through_a_pipe() {
    coded(
        "hardline-destructive",
        &[
            "find / -type f -print0 | xargs -0 rm -f",
            "find / -type f | xargs rm",
            "find / -type f | xargs -n1 sh -c 'rm \"$1\"' _",
            "find / -type f | parallel rm {}",
            "cd / && find . -type f | xargs rm -f",
            "fd . / | xargs rm -f",
        ],
        false,
    );
    allowed(
        &[
            "find / -type f | xargs grep -l rm",
            "find build -type f -print0 | xargs -0 rm -f",
            "find ~ -name '*.jpeg' | xargs -I{} mv {} pics",
            "find ~ -name '*.jpeg' -exec mv {} pics \\;",
            "find / -type f | head",
        ],
        false,
    );
}

#[test]
fn find_runs_no_command_that_removes_a_root() {
    coded(
        "hardline-destructive",
        &[
            "find / -exec sh -c 'rm -rf {}' \\;",
            "find / -exec env -S 'rm -rf {}' \\;",
            "find / -exec sh -c 'unlink \"$1\"' _ {} \\;",
            "yes | find / -ok rm -rf {} \\;",
            "find / -okdir rm {} \\;",
            "find / -execdir rm {} +",
            "find / -type f -exec truncate -s 0 {} \\;",
            "find / -exec sh -c ': > \"$1\"' _ {} \\;",
        ],
        false,
    );
    allowed(
        &[
            "find / -exec sh -c 'ls \"$1\"' _ {} \\;",
            "find / -name '*.rm' -exec grep -l rm {} +",
            "find build -exec sh -c 'rm -rf {}' \\;",
            "find build -ok rm {} \\;",
        ],
        false,
    );
}

#[test]
fn quotes_in_a_quoted_element_do_not_hide_an_array() {
    denied(
        &[
            r#"cd C:\; Remove-Item -Recurse -Force '-Exclude:"a"',Windows"#,
            r#"cd C:\; Remove-Item -Recurse -Force "-Exclude:'a'",Windows"#,
            r#"cd C:\; Remove-Item -Recurse -Force '-Exclude:''a''',Windows"#,
            r#"cd C:\; Remove-Item -Recurse -Force "-Exclude:`"a`"",Windows"#,
            r#"cd C:\; Remove-Item -Recurse -Force '-Include:a;b',Windows"#,
            r"cd C:\; Remove-Item -Recurse -Force '-Exclude:a',Windows",
        ],
        true,
    );
    coded(
        "self_repo_guard",
        &[
            r#"Copy-Item -Recurse '-Exclude:"a"',other/ref .collab"#,
            r#"Copy-Item -Recurse "-Exclude:'a'",other/ref .collab"#,
        ],
        true,
    );
    allowed(
        &[
            r#"cd C:\; Remove-Item -Recurse build -Exclude:"a","b""#,
            r#"Write-Output '-Exclude:"a"',b"#,
        ],
        true,
    );
}

#[test]
fn options_give_the_expression_of_rename() {
    coded(
        "self_repo_guard",
        &[
            "rename -e's/grants/x/' s/../.collab/ref/grants.md",
            "rename -e 's/grants/x/' s/../.collab/ref/grants.md",
            "rename -ve 's/grants/x/' s/../.collab/ref/grants.md",
            "rename -E 's/grants/x/' s/../.collab/ref/grants.md",
            "rename --expr='s/grants/x/' s/../.collab/ref/grants.md",
            "rename --expr 's/grants/x/' s/../.collab/ref/grants.md",
            "rename -f x.pl s/../.collab/ref/grants.md",
            "rename --file=x.pl s/../.collab/ref/grants.md",
            "rename s/../.collab/ref/grants.md",
        ],
        false,
    );
    allowed(
        &[
            "rename 's/.collab/ref/' *.txt",
            "rename -v 's/a/b/' *.txt",
            "rename -e 's/a/b/' build/*.txt",
        ],
        false,
    );
}

#[test]
fn options_of_rsync_name_files_to_write() {
    coded(
        "self_repo_guard",
        &[
            "cd .collab/ref && rsync --log-file=grants.md ./",
            "cd .collab/ref && rsync --log-file grants.md ./",
            "rsync --log-file=.collab/ref/grants.md a/ b/",
            "rsync --write-batch=.collab/ref/grants.md a/ b/",
            "rsync --only-write-batch=.collab/ref/grants.md a/ b/",
            "rsync -a --backup --backup-dir=.collab/ref a/ b/",
            "rsync -a --partial-dir=.collab/ref a/ b/",
            "rsync -a --temp-dir=.collab/ref a/ b/",
            "rsync -aT .collab/ref a/ b/",
        ],
        false,
    );
    allowed(
        &[
            "rsync --list-only .collab/ref/",
            "rsync -a --log-file=sync.log a/ b/",
            "rsync -a --backup-dir=old .collab/ backup/",
        ],
        false,
    );
}

#[test]
fn a_redirection_empties_the_files_of_find() {
    coded(
        "self_repo_guard",
        &[
            "find .collab -type f -exec sh -c ': > \"$1\"' _ {} \\;",
            "find .collab -type f -exec sh -c 'cat /dev/null > {}' \\;",
            "find .collab -type f | parallel ': > {}'",
            "find .collab -type f | xargs -I{} sh -c ': > {}'",
            "find .collab -type f -exec cp /dev/null {} \\;",
            "find .collab -type f -exec sed -i s/a/b/ {} +",
            "find .collab -type f -exec dd if=/dev/null of={} \\;",
        ],
        false,
    );
    allowed(
        &[
            "find .collab -type f | sh -c 'while read -r f; do grep -i \"rm\" \"$f\"; done'",
            "find .collab -type f | sh -c 'while read -r f; do if test -s \"$f\"; then cat \"$f\"; fi; done'",
            "find .collab -type f -exec sh -c 'grep rm \"$1\" 2> /dev/null' _ {} \\;",
            "find .collab -type f -exec cp {} backup \\;",
            "find build -type f -exec sh -c ': > \"$1\"' _ {} \\;",
        ],
        false,
    );
}

#[test]
fn short_names_of_commands_write_the_grants_file() {
    coded(
        "self_repo_guard",
        &[
            "clc .collab/ref/grants.md",
            "mi .collab/ref/grants.md old.md",
            "cpi other.md .collab/ref/grants.md",
            "rni .collab/ref/grants.md old.md",
            "ni .collab/ref/grants.md -Force",
            "si .collab/ref/grants.md x",
        ],
        true,
    );
    coded(
        "self_repo_guard",
        &[
            "find .collab -exec clc {} \\;",
            "find .collab -exec pwsh -c 'mi {} old' \\;",
            "find . -name grants.md -delete",
            "find . -iname GRANTS.MD -exec rm {} \\;",
            "find . -path '*/ref/grants.md' -delete",
            "find . -name 'grants*' -delete",
            "find . -type f -name grants.md -exec mv {} old \\;",
        ],
        false,
    );
    allowed(
        &[
            "find . -name grants.md",
            "find . -name grants.md -exec cat {} \\;",
            "find build -name '*.md' -delete",
            "find build -name '*' -delete",
            "find build ! -name grants.md -delete",
            "find build -name 'graph*' -delete",
        ],
        false,
    );
}

#[test]
fn git_moves_no_protected_branch() {
    branches(
        "deny",
        &[
            "git symbolic-ref refs/heads/main refs/heads/topic",
            "git symbolic-ref -d refs/heads/main",
            "git symbolic-ref refs/heads/topic refs/heads/main",
            "git symbolic-ref HEAD refs/heads/main && git commit -m x",
            "git symbolic-ref -m why HEAD refs/heads/main && git commit -m x",
            "git-symbolic-ref refs/heads/main refs/heads/topic",
            "git push --m origin",
            "git push --b origin",
            "git push --mirror origin",
            "git switch main && git merge topic",
            "git checkout main && git merge --no-ff topic",
            "git checkout main && git-merge topic",
            "git checkout main && git cherry-pick abc",
            "git checkout main && git revert abc",
            "git checkout main && git am x.patch",
            "git checkout main && git rebase topic",
            "git checkout topic && git rebase next main",
            "git checkout main && git reset --hard HEAD~1",
            "git checkout main && git reset --ha HEAD~1",
        ],
    );
    branches(
        "allow",
        &[
            "git symbolic-ref HEAD",
            "git symbolic-ref --short HEAD",
            "git symbolic-ref refs/remotes/origin/HEAD refs/remotes/origin/main",
            "git checkout main && git symbolic-ref HEAD refs/heads/topic && git commit -m x",
            "git checkout topic && git merge main",
            "git checkout topic && git rebase main",
            "git checkout topic && git rebase -x 'cargo test' main",
            "git checkout topic && git reset --hard origin/main",
            "git checkout main && git merge --abort",
            "git checkout main && git reset --soft HEAD",
            "git checkout main && git cherry-pick -n abc",
        ],
    );
}

#[test]
fn commands_inside_git_commands_are_read() {
    branches(
        "deny",
        &[
            "git submodule foreach 'git push origin main'",
            "git submodule foreach --recursive git push origin main",
            "git -C sub submodule --quiet foreach 'git push origin main'",
            "git rebase -x 'git push origin main' HEAD~2",
            "git rebase -ix 'git push origin main' HEAD~2",
            "git rebase --exec='git push origin main' HEAD~2",
            "git rebase --exec 'git push origin main' HEAD~2",
            "git bisect run git push origin main",
            "git bisect run sh -c 'git push origin main'",
            "git filter-branch --tree-filter 'git push origin main' HEAD",
        ],
    );
    coded(
        "hardline-destructive",
        &[
            "git submodule foreach 'rm -rf /'",
            "git submodule foreach --recursive rm -rf /",
            "git rebase -x 'rm -rf /' HEAD~2",
            "git rebase --exec 'rm -rf /' HEAD~2",
            "git bisect run rm -rf /",
            "git filter-branch --index-filter 'rm -rf /' HEAD",
            "git filter-branch --tree-filter='rm -rf /' HEAD",
        ],
        false,
    );
    allowed(
        &[
            "git submodule foreach 'git status'",
            "git submodule foreach git fetch",
            "git rebase -x 'cargo test' HEAD~2",
            "git bisect run cargo test",
            "git submodule update --init",
        ],
        false,
    );
}

#[test]
fn system_folders_are_roots() {
    coded(
        "hardline-destructive",
        &[
            "rm -rf /System",
            "rm -rf /Library",
            "rm -rf /Applications",
            "rm -rf /dev",
            "rm -rf /proc",
            "rm -rf /sys",
            "rm -rf /sys/*",
        ],
        false,
    );
    allowed(
        &[
            "rm -rf /src/example/dev",
            "rm -rf library",
            "rm -rf /tmp/sys",
        ],
        false,
    );
}
