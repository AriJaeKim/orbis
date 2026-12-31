//! Fifteenth review round: operands of `find -f`, arrays of `Start-Process`, commands that Git
//! runs, option values of Git, the search patterns and folders of listers, variables that hold
//! listed names, and scripts that write to a listed file.
//! Parser inputs only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, branches_with, coded, denied, results_in};

const REPO: &str = "self_repo_guard";
const ROOT: &str = "hardline-destructive";

#[test]
fn a_starting_point_of_find_can_look_like_an_expression() {
    coded(
        ROOT,
        &[
            "find -f -a / -delete",
            "find -f -a / | xargs rm -f",
            "find -f '(' / -delete",
            "find -f '!' / -delete",
            "find -f -a -f / -- -delete",
        ],
        false,
    );
    allowed(
        &[
            "find -f -a build -delete",
            "find -f -a build | xargs rm -f",
            "find build '(' -name a -o -name b ')' -delete",
        ],
        false,
    );
}

#[test]
fn start_process_reads_an_array_in_parentheses() {
    denied(
        &[
            "Start-Process bash -ArgumentList @('-c','echo ok; rm -rf /')",
            "Start-Process bash -ArgumentList ('-c','rm -rf /')",
            "Start-Process bash -ArgumentList ('-c','echo ok; rm -rf /')",
            "saps bash -ArgumentList @('-c','echo ok; rm -rf /')",
            "start bash -ArgumentList @('-c','echo ok; rm -rf /')",
        ],
        true,
    );
    branches_with(
        "PowerShell",
        "deny",
        &[
            "Start-Process bash -ArgumentList @('-c','echo ok; git push --force origin main')",
            "Start-Process bash -ArgumentList ('-c','git push --force origin main')",
        ],
    );
    allowed(
        &[
            "Start-Process bash -ArgumentList @('-c','echo ok; ls')",
            "Start-Process notepad -ArgumentList @('a.txt','b.txt')",
            "Start-Process cargo -ArgumentList @('test','--lib')",
        ],
        true,
    );
}

#[test]
fn submodule_foreach_joins_its_words() {
    coded(
        ROOT,
        &[
            "git submodule foreach 'rm -rf' /",
            "git submodule foreach --recursive 'rm -rf' /",
            "git submodule --quiet foreach 'rm -rf /'",
        ],
        false,
    );
    branches(
        "deny",
        &[
            "git submodule foreach 'git push' origin main",
            "git submodule foreach 'git push --force' origin main",
        ],
    );
    branches(
        "allow",
        &[
            "git submodule foreach 'git status' --short",
            "git submodule foreach git commit -m 'x; git push origin main'",
        ],
    );
    allowed(&["git submodule foreach 'rm -rf' build"], false);
}

#[test]
fn dashed_git_programs_are_read() {
    coded(
        ROOT,
        &[
            "git-rebase -x 'rm -rf /' HEAD~2",
            "git-submodule foreach 'rm -rf /'",
            "git-bisect run rm -rf /",
            "/usr/lib/git-core/git-submodule foreach 'rm -rf' /",
        ],
        false,
    );
    branches(
        "deny",
        &[
            "git-rebase next main",
            "git-\"rebase\" next main",
            "git checkout main && git-merge topic",
            "git checkout main && git-cherry-pick topic",
            "git checkout main && git-revert HEAD",
            "git checkout main && git-am a.patch",
            "git checkout main && git-reset --hard HEAD~1",
            "git-submodule foreach 'git push origin main'",
        ],
    );
    branches(
        "allow",
        &[
            "git-rebase main topic",
            "git-submodule foreach 'git status'",
            "git checkout topic && git-merge main",
        ],
    );
}

#[test]
fn values_of_git_options_are_not_options() {
    branches(
        "deny",
        &[
            "git symbolic-ref -qd refs/heads/main",
            "git symbolic-ref -d refs/heads/main",
            "git checkout main && git merge -m --abort topic",
            "git checkout main && git merge -m -h topic",
            "git checkout main && git merge -m --squash topic",
            "git checkout main && git merge -X --abort topic",
            "git checkout main && git merge -s --quit topic",
            "git checkout main && git reset --q --hard HEAD~1",
            "git checkout main && git reset --h HEAD~1",
            "git rebase --empty drop next main",
            "git rebase --whitespace fix next main",
            "git rebase --onto --abort next main",
        ],
    );
    branches(
        "allow",
        &[
            "git checkout main && git merge --abort",
            "git checkout main && git rebase --abort",
            "git checkout main && git cherry-pick --quit",
            "git checkout topic && git merge -m --abort main",
            "git rebase --empty drop main topic",
        ],
    );
}

#[test]
fn a_search_pattern_is_not_a_folder() {
    allowed(
        &[
            "rg -l '/etc' src | xargs sed -i 's|/etc|/opt|g'",
            "rg -l .collab src | xargs sed -i 's/a/b/'",
            "rg -l -e .collab src | xargs sed -i 's/a/b/'",
            "rg -l --regexp /etc src | xargs sed -i 's/a/b/'",
            "rg -l -g '*.rs' .collab src | xargs sed -i 's/a/b/'",
            "grep -rl .collab src | xargs sed -i 's/a/b/'",
            "grep -rl --include '*.rs' /etc src | xargs sed -i 's/a/b/'",
            "grep -rle /etc src | xargs sed -i 's/a/b/'",
            "fd '/etc' src | xargs rm",
            "fd .collab src | xargs rm",
            "cat names | grep .collab | xargs sed -n 1p",
        ],
        false,
    );
    coded(
        REPO,
        &[
            "rg --files .collab | xargs rm",
            "rg -l owner .collab | xargs rm",
            "rg -le owner .collab | xargs rm",
            "rg -l -e owner .collab | xargs rm",
            "rg -l --regexp=owner .collab | xargs rm",
            "grep -rl owner .collab | xargs rm",
            "grep -rl -f names .collab | xargs rm",
            "cd .collab && rg -l owner | xargs rm",
            "fd . .collab | xargs rm",
            "fd --search-path .collab md | xargs rm",
            "fd -C .collab md | xargs rm",
        ],
        false,
    );
    coded(
        ROOT,
        &[
            "rg --files / | xargs rm",
            "grep -rl owner /etc | xargs rm",
            "fd . / | xargs rm",
        ],
        false,
    );
}

#[test]
fn folders_of_ls_and_git_are_known() {
    coded(
        ROOT,
        &[
            "ls -d /* | xargs rm -rf",
            "ls / | xargs rm -rf",
            "cd / && ls | xargs rm -rf",
            "ls -d ~/* | xargs rm -rf",
        ],
        false,
    );
    coded(
        REPO,
        &[
            "git -C .collab ls-files | xargs rm",
            "git -C .collab ls-files ref | xargs rm",
            "git ls-files .collab | xargs rm",
        ],
        false,
    );
    allowed(
        &[
            "ls -d build/* | xargs rm",
            "ls | xargs rm",
            "ls -t ~/*.log | xargs rm",
            "git -C build ls-files | xargs rm",
            "git ls-files -x .collab build | xargs rm",
            "ls /etc | xargs echo",
        ],
        false,
    );
}

#[test]
fn a_loop_does_not_remove_what_it_reads() {
    coded(
        ROOT,
        &[
            "find / -type f | while read -r f; do rm -f \"$f\"; done",
            "find / -type f | while IFS= read -r -d '' f; do rm -f \"$f\"; done",
            "while read -r f; do rm -f \"$f\"; done < <(find / -type f)",
            "find / -type f | while read -r f; do g=$f; rm -f \"$g\"; done",
            "mapfile -t a < <(find / -type f); rm -f \"${a[@]}\"",
            "mapfile -t a < <(find / -type f); for f in \"${a[@]}\"; do rm -f \"$f\"; done",
            "echo / | while read -r d; do rm -rf \"$d\"; done",
        ],
        false,
    );
    coded(
        REPO,
        &[
            "find .collab -type f | while read -r f _; do rm \"$f\"; done",
            "find .collab -type f | while read -r _ f; do rm \"$f\"; done",
            "find .collab -type f | while read -r; do rm \"$REPLY\"; done",
            "find .collab -type f | while read -d '' -r; do rm \"$REPLY\"; done",
            "find .collab -type f | while read -a f; do rm \"${f[0]}\"; done",
            "find .collab -type f | while read -p rm f; do rm \"$f\"; done",
            "while read -r f; do rm -f \"$f\"; done < <(find .collab -type f)",
            "while read -r -u 3 f; do rm -f \"$f\"; done 3< <(find .collab -type f)",
            "while read -r f; do rm -f \"$f\"; done <<< \"$(find .collab -type f)\"",
            "while read -r f; do if [ -f \"$f\" ]; then rm \"$f\"; fi; done < <(find .collab)",
            "while read -r f; do case $f in *.md) rm \"$f\";; esac; done < <(find .collab)",
            "while read -r f; do for i in 1 2; do rm \"$f\"; done; done < <(find .collab)",
            "while read -r f; do if true; then if true; then rm \"$f\"; fi; fi; done < <(find .collab)",
            "while read -r f; do (rm \"$f\"); if true; then :; fi; done < <(find .collab)",
            "find .collab -type f | { mapfile -t a; rm \"${a[@]}\"; }",
            "find .collab -type f | { readarray -t; rm \"${MAPFILE[@]}\"; }",
        ],
        false,
    );
    allowed(
        &[
            "find build -type f | while read -r f; do rm -f \"$f\"; done",
            "while read -r f; do rm -f \"$f\"; done < <(find build -type f)",
            "while read -r f; do if true; then rm \"$f\"; fi; done < <(find build -type f)",
            "while read -r f; do if true; then rm \"$f\"; fi; done < l; cat < <(find .collab)",
            "while read -r f; do cat \"$f\"; done < <(find .collab -type f)",
            "while read -r f; do rm -f \"$f\"; done < names.txt",
            "find / -type f | while read -r f; do echo \"$f\"; done",
            "find / -type f | while read -r f; do rm -f \"build/$f\"; done",
            "find .collab | while read -r f; do echo \"$f\"; done; ls build | while read -r f; do rm \"$f\"; done",
            "find .collab | while read -r f; do echo \"$f\"; done; for f in a b; do rm $f; done",
            "find / -name '*.o' | while read -r f; do rm \"$g\"; done",
        ],
        false,
    );
}

#[test]
fn a_loop_over_the_arguments_of_a_script_is_read() {
    coded(
        ROOT,
        &[
            "echo / | xargs sh -c 'for f; do unlink \"$f\"; done' _",
            "for f do rm -rf /; done",
            "echo / | xargs sh -c 'for f do unlink \"$f\"; done' _",
            "echo / | xargs sh -c 'for f in \"$@\"; do unlink \"$f\"; done' _",
            "echo / | xargs sh -c 'for f in \"$@\"; do rm -rf \"${f}\"; done' _",
        ],
        false,
    );
    coded(
        REPO,
        &["echo .collab/ref/grants.md | xargs sh -c 'for f; do unlink \"$f\"; done' _"],
        false,
    );
    allowed(
        &[
            "echo build | xargs sh -c 'for f; do unlink \"$f\"; done' _",
            "echo / | xargs sh -c 'for f; do ls \"$f\"; done' _",
        ],
        false,
    );
}

#[test]
fn piped_objects_are_not_written() {
    coded(
        REPO,
        &[
            "gci .collab -Recurse -File | Set-Content -Value ''",
            "gci .collab -Recurse -File | % { Set-Content $_.FullName '' }",
            "gci .collab -Recurse -File | % { Set-Content -Path $_.FullName -Value '' }",
            "gci .collab -Recurse -File | % { '' | Out-File $_.FullName }",
            "gci .collab -Recurse -File | % { '' > $_.FullName }",
            "gci .collab -Recurse -File | ForEach-Object { sc $PSItem.FullName '' }",
        ],
        true,
    );
    allowed(
        &[
            "Get-ChildItem .collab | Out-File list.txt",
            "Get-ChildItem .collab | Out-File -FilePath list.txt",
            "Get-ChildItem .collab | Set-Content names.txt",
            "Get-ChildItem .collab | Set-Content -Path names.txt",
            "Get-ChildItem build | Set-Content -Value ''",
            "Get-ChildItem .collab > list.txt",
        ],
        true,
    );
}

#[test]
fn only_the_given_file_counts_as_overwritten() {
    allowed(
        &[
            "find ~ -name '*.md' -exec sh -c 'pandoc \"$1\" > \"${1%.md}.html\"' _ {} \\;",
            "find ~ -name '*.pl' -exec perl -Mstrict -c {} \\;",
            "find ~ -name '*.pl' -exec perl -ne 'print if /i/' {} \\;",
            "find ~ -name '*.pl' -exec perl -wc {} \\;",
            "find ~ -name '*.log' -exec sh -c 'cp \"$1\" build' _ {} \\;",
            "find .collab -type f | while read -r f; do cp \"$f\" build; done",
            "find .collab -type f | while read -r f; do echo \"$f\" >> list.txt; done",
            "find .collab -type f -exec awk '{print}' {} +",
        ],
        false,
    );
    coded(
        REPO,
        &[
            "find .collab -type f | while read -r f; do cp /dev/null \"$f\"; done",
            "find .collab -type f | while read -r f; do install /dev/null \"$f\"; done",
            "find .collab -type f | while read -r f; do : > \"$f\"; done",
            "find .collab -type f -exec awk -i inplace '{}' {} +",
            "find .collab -type f -exec gawk -i inplace '{}' {} +",
            "find .collab -type f -exec ruby -i -pe '$_.upcase!' {} +",
            "find .collab -type f -exec perl -pi -e 's/a/b/' {} +",
            "find .collab -type f -exec perl -i.bak -pe 's/a/b/' {} +",
        ],
        false,
    );
    coded(
        ROOT,
        &[
            "find / -type f -exec sh -c ': > \"$1\"' _ {} \\;",
            "find / -type f -exec sh -c 'cp /dev/null \"$1\"' _ {} \\;",
            "find / -type f -exec perl -pi -e 's/a/b/' {} +",
        ],
        false,
    );
}

#[test]
fn a_test_that_matches_everything_selects_nothing() {
    coded(
        ROOT,
        &[
            "find / -name '*' -exec mv {} /tmp/x \\;",
            "find / ! -name keep -exec mv {} /tmp/x \\;",
            "find / -not -name keep -exec mv {} /tmp/x \\;",
            "find / ! '(' -name keep ')' -exec mv {} /tmp/x \\;",
            "find / -name '*.x' -o -exec mv {} /tmp/x \\;",
            "find / -name '*' | xargs mv -t /tmp/x",
            "find / -path '/etc/*' -exec mv {} /tmp/x \\;",
            "rm -rf /private/etc",
            "rm -rf /private",
            "rm -rf /private/var",
        ],
        false,
    );
    allowed(
        &[
            "find ~ -name '*.jpeg' -exec mv {} pics \\;",
            "find ~ '(' -name '*.jpeg' -o -name '*.png' ')' -exec mv {} pics \\;",
            "find ~ -type f ! -name keep.png -name '*.png' -exec mv {} pics \\;",
            "find ~ -name '*.jpeg' | xargs -I{} mv {} pics",
            "rm -rf /private/tmp/build",
        ],
        false,
    );
}

#[test]
fn chained_git_listings_fail_closed_within_the_expansion_budget() {
    let invocation = format!(
        "git -c r.p=a -c r.p=b {}ls-files old.txt | xargs git rm -f",
        "for-each-repo --config=r.p ".repeat(16)
    );
    let chained = vec![invocation.as_str(); 20].join(" && ");
    let started = std::time::Instant::now();
    coded(REPO, &[&chained], false);
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_millis(100),
        "chained Git listings took {elapsed:?}"
    );
}

#[test]
fn repeated_git_commands_are_inspected_by_command_guards() {
    branches(
        "deny",
        &[
            "git for-each-repo --config=r.p --end-of-options -C x push origin main",
            "git-for-each-repo --config=r.p push --force origin main",
            "git-for-each-repo --config=r.p submodule foreach 'git push --force origin main'",
        ],
    );
    coded(
        REPO,
        &[
            "git for-each-repo --config=r.p rm -rf .collab",
            "git for-each-repo --config=r.p --end-of-options -C .collab rm -rf ref",
            "git for-each-repo --config=r.p --end-of-options -c a.b=c rm -rf .collab",
            "git -c r.p=.collab for-each-repo --config=r.p rm -rf ref",
            "git -c R.P=.collab for-each-repo --c r.p -- -C ref rm grants.md",
            "git for-each-repo --conf=r.p rm -rf ref",
            "git for-each-repo --config r.p mv grants.md elsewhere",
            "git for-each-repo --config=r.p clean -fd",
            "git -c r.p=safe for-each-repo --config=r.p clean -fd",
            "git -c r.p=safe for-each-repo --config=r.p rm -rf ref",
            "git -c r.p=.fleet-watch -c r.p=other for-each-repo --config=r.p rm -rf daemon.toml",
            "git -c r.p=.fleet-watch -c r.p=other for-each-repo --config=r.p ls-files daemon.toml | xargs git rm -f",
            "git -c r.p=build --config-env=r.p=E for-each-repo --keep-going --config=r.p rm -rf ref",
            "git -c r.p=safe for-each-repo --config=r.p ls-files ref | xargs git rm -f",
            "git --shallow-file x rm -rf .collab",
            "git for-each-repo --config=r.p -- --shallow-file x rm -rf .collab",
            "git for-each-repo --config=r.p clean -fd .collab",
            "git -C .collab for-each-repo --config=r.p -- -C ref rm grants.md",
            "git for-each-repo --config=r.p ls-files .collab | xargs git rm -f",
        ],
        false,
    );
    coded(
        ROOT,
        &[
            "git-for-each-repo --config=r.p -- -c alias.x='!rm -rf /' x",
            "git for-each-repo --config=r.p --end-of-options -c a.b=c submodule foreach 'rm -rf /'",
            "git for-each-repo --config=r.p submodule foreach 'rm -rf /'",
            "git for-each-repo --config=r.p rebase --exec 'rm -rf /' HEAD~2",
            "git for-each-repo --config=r.p bisect run rm -rf /",
        ],
        false,
    );
    allowed(
        &[
            "git for-each-repo --config=r.p status",
            "git -c r.p=safe for-each-repo --config=r.p status",
            "git -c r.p=safe for-each-repo --config=r.p rm --dry-run ref",
            "git -c r.p=safe for-each-repo --config=r.p rm --cached ref",
            "git -c r.p=safe for-each-repo --config=r.p rm old.txt",
            "git -c r.p=.collab for-each-repo --config=r.p status",
            "git -c r.p=.collab for-each-repo --config=r.p rm --dry-run ref",
            "git for-each-repo --conf r.p rm --cached .collab",
            "git-for-each-repo --c=r.p log",
            "git for-each-repo --config=r.p rm --dry-run .collab",
        ],
        false,
    );
}

#[test]
fn git_does_not_remove_the_grants() {
    coded(
        REPO,
        &[
            "git ls-files .collab | xargs git rm -f",
            "git rm -f .collab/ref/grants.md",
            "git rm -rf .collab",
            "git -C .collab rm ref/grants.md",
            "git-rm .collab/ref/grants.md",
            "git mv .collab/ref/grants.md old.md",
            "git clean -fdx .collab",
            "find . -regex '.*/grants.md' -delete",
            "find . -iregex '.*grants.md' -delete",
            "find . -name '*grants.md' -delete",
        ],
        false,
    );
    allowed(
        &[
            "git rm -f build/old.md",
            "git rm --cached .collab/ref/grants.md",
            "git rm -n .collab/ref/grants.md",
            "git clean -fdx build",
            "git ls-files build | xargs git rm -f",
            "find . -name '*.rs' -delete",
        ],
        false,
    );
    results_in(
        "/src/example/.collab/ref",
        &["git rm grants.md", "ls | xargs git rm"],
        false,
        Some(REPO),
    );
}
