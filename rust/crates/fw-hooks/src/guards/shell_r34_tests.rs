//! Thirty-fourth review round: options after an expansion, one layer of carets in a `for /f`,
//! other ways to run a text in PowerShell, what keeps or changes the branch, and Git commands
//! that run others.
use super::r17::pushes;
use std::time::{Duration, Instant};

/// Each text acts on `main`, and with `topic` in its place nothing in it is denied.
fn denies_main(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "deny", "{text:?}");
        let text = text.replace("main", "topic");
        assert_ne!(pushes(&text), "deny", "{text:?}");
    }
}

fn asks(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "unclear", "{text:?}");
    }
}

fn allows(texts: &[&str]) {
    for text in texts {
        assert_eq!(pushes(text), "allow", "{text:?}");
    }
}

#[test]
fn r34_options_and_paths_around_an_expansion_hide_no_push() {
    asks(&[
        r#""$(echo git)" --no-pager push origin main"#,
        r#""$(echo git)" -C . push origin main"#,
        "`echo git` --no-pager push origin main",
        r#""/path/to/$(echo git)" push origin main"#,
        "cat <<EOF >/dev/null\nEOF\ngit -C $(pwd) --no-pager push origin main",
        "git -C $(pwd)/. push origin main",
        "sudo $(echo git) push origin main",
        "$(echo git) $(echo push) origin main",
        "git -C $(pwd) $(echo push) origin main",
    ]);
    denies_main(&[
        "$(true)git push origin main",
        "git -c user.name=$(echo a) --no-pager push origin main",
        "git -C $(pwd) --no-pager switch main; git commit -m x",
    ]);
    allows(&[
        "$(date); git status",
        "git -C $(pwd) status",
        r#"echo "$(date)"; git push origin topic"#,
        "git log $(git merge-base a b)..HEAD",
        "git diff `git rev-parse HEAD`",
        "cat $(a) $(b) $(c)",
        "cat <<EOF\n$(date)\n$(id)\nEOF\ngit push origin topic",
        "cat <<'EOF' > x.md\n```bash\ngit commit -m x\n```\nEOF\ngit push origin topic",
        "git commit -m \"$(cat <<'EOF'\nfix: `a`\n\n`c` commit\nEOF\n)\" && git push origin topic",
    ]);
}

#[test]
fn r34_cmd_drops_one_layer_of_carets_in_a_loop() {
    denies_main(&[
        r#"cmd /c 'for /f %i in (''echo ^^^" ^& git push origin main ^& echo ^^^"'') do @echo ok'"#,
        r#"cmd /c 'for /f "usebackq" %i in (`echo ^^^" ^& git push origin main ^& echo ^^^"`) do @echo ok'"#,
        "cmd /c 'for /f %i in (''git push origin main'') do @echo ok'",
        r#"cmd /c "for /f %i in ('echo ^) ^& git push origin main') do @echo ok""#,
    ]);
    allows(&["cmd /c 'for /f %i in (''git status'') do @echo ok'"]);
}

#[test]
fn r34_powershell_members_run_their_text() {
    denies_main(&[
        "[scriptblock]::Create.Invoke('git push origin main')[0].Invoke()",
        "$ExecutionContext.InvokeCommand.InvokeScript.Invoke('git push origin main')",
        "$ExecutionContext.InvokeCommand.NewScriptBlock.Invoke('git push origin main').Invoke()",
        "[powershell]::Create().AddScript.Invoke('git push origin main').Invoke()",
        "$ExecutionContext.InvokeCommand.ExpandString('$(git push origin main)')",
        "$ExecutionContext.InvokeCommand.ExpandString('a\"@ $(git push origin main)')",
        "$ExecutionContext.InvokeCommand.ExpandString.Invoke('$(git push origin main)')",
    ]);
    asks(&[
        "[Diagnostics.Process]::Start('git','push origin main')",
        "(New-Object -ComObject WScript.Shell).Run('git push origin main')",
        "(New-Object -ComObject WScript.Shell).Exec('git push origin main')",
        "$a = 'git push origin main'; [scriptblock]::Create($a).Invoke()",
    ]);
    allows(&["$t.Start(); git status"]);
}

#[test]
fn r34_powershell_groups_hide_no_text() {
    denies_main(&[
        "iex ('git push origin main')",
        "iex(\"git push origin main\")",
        "iex $('git push origin main')",
        "iex @('git push origin main')",
        "iex (@'\ngit push origin main\n'@)",
        "iex ('git push ' + 'origin main')",
        "iex ('g' + 'it push origin main')",
        "iex -Command ('git push origin main')",
        "iex -Command:'git push origin main'",
        "Invoke-Expression (('git push origin main'))",
        "[scriptblock]::Create(('git push origin main')).Invoke()",
        "[scriptblock]::Create([string]'git push origin main').Invoke()",
        "[scriptblock]::Create([string[]]'git push origin main').Invoke()",
        "[scriptblock]::Create('git push ' + 'origin main').Invoke()",
        "git push origin ('main')",
        "git push origin $('main')",
        "& ('g'+'it') push origin main",
        "git @('push','origin','main')",
        "'git push origin main' | iex",
        "('git push origin main') | iex",
        "'git push origin main' | powershell -Command -",
    ]);
    asks(&[
        "iex ('git {0} origin main' -f 'push')",
        "iex ('push origin main'.Insert(0, 'git '))",
        "$a = 'git push origin main'; iex $a",
        "('git push ' + 'origin main') | % { iex $_ }",
        "echo 'git push origin main' | bash",
        "saps ('git') -ArgumentList push,origin,main",
        "Start-Process -FilePath ('git') -ArgumentList 'push origin main'",
        "git push origin ('main ').Trim()",
        "git push origin ('xmain'.Substring(1))",
    ]);
    allows(&[
        "iex ('git status')",
        "('git status') | iex",
        "('git push origin topic') | iex",
        "start chrome 'https://github.com/x.git'",
        "irm https://astral.sh/uv/install.ps1 | iex",
        "git add ('a.txt')",
        "git commit -m ('fix' + ' it')",
        "git push origin ('topic')",
    ]);
}

#[test]
fn r34_restoring_files_keeps_the_branch() {
    denies_main(&[
        "git checkout main; git checkout .; git commit -m x",
        "git switch main; git checkout HEAD README.md; git commit -m x",
        "git switch main; git checkout HEAD; git commit -m x",
        "git switch main; git checkout side README.md; git commit -m x",
        "git switch main; git checkout -p side </dev/null; git commit -m x",
        "git switch main; git checkout -- README.md; git commit -m x",
    ]);
    // This may be a file or a branch.
    asks(&["git checkout main; git checkout README.md; git commit -m x"]);
    allows(&[
        "git switch main; git checkout -b topic; git commit -m x",
        "git switch main; git switch topic; git commit -m x",
    ]);
}

#[test]
fn r34_other_commands_reach_a_branch() {
    denies_main(&[
        "git branch -M main; git commit -m x",
        "git symbolic-ref HEAD refs/heads/main; git commit -m x",
        "git switch heads/main; git commit -m x",
    ]);
    // What stands after the `||` may not run.
    asks(&[
        "git checkout main || git checkout topic; git commit -m x",
        "git switch main || git switch topic; git commit -m x",
    ]);
    allows(&[
        "git branch -m old new; git commit -m x",
        "git switch topic || git switch -c topic; git commit -m x",
    ]);
}

#[test]
fn r34_git_commands_run_others() {
    denies_main(&[
        "git rebase -x 'git push origin main' HEAD~1",
        "git rebase --exec 'git push origin main' HEAD~1",
        "git rebase --exec='git push origin main' HEAD~1",
        "git rebase -i -x 'git push origin main' HEAD~1",
        "git bisect run git push origin main",
        "git bisect run sh -c 'git push origin main'",
        "git submodule foreach git push origin main",
        "git submodule foreach --recursive 'git push origin main'",
        "git submodule --quiet foreach 'git push origin main'",
    ]);
    allows(&[
        "git rebase -x 'cargo test' HEAD~3",
        "git bisect run cargo test",
        "git submodule foreach git pull",
        "git submodule update --init",
    ]);
}

#[test]
fn r34_an_interpreter_may_run_a_push() {
    asks(&[
        "python - <<'E'\nimport os\nos.system('git push origin main')\nE",
        "node <<'E'\nrequire('child_process').execSync('git push origin main')\nE",
        "cat <<'E' | python3.12 -\nimport os; os.system('git push origin main')\nE",
        "py -3 - <<E\nimport subprocess\nsubprocess.run(['git','push','origin','main'])\nE",
    ]);
    allows(&["python - <<'E'\nimport subprocess\nsubprocess.run(['git','status'])\nE"]);
}

#[test]
fn r34_nested_values_take_bounded_time() {
    for (unit, end) in [
        ("iex (", ")"),
        ("[scriptblock]::Create((", "))"),
        ("a || (", ")"),
        ("git rebase -x '", "'"),
        ("'a' + ", ""),
    ] {
        let began = Instant::now();
        let count = 32 * 1024 / (unit.len() + end.len());
        let text = format!("{}{}", unit.repeat(count), end.repeat(count));
        assert_ne!(pushes(&format!("git status\n{text}\n")), "deny");
        let elapsed = began.elapsed();
        assert!(elapsed < Duration::from_secs(20), "{unit:?}: {elapsed:?}");
    }
}
