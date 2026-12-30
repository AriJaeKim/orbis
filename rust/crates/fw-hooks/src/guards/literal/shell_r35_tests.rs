//! Thirty-fifth review round: values that PowerShell only knows when it runs the text, other
//! places and earlier branches, and Git commands and scripts that run others.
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
fn r35_a_computed_value_in_powershell_hides_no_push() {
    asks(&[
        "git ('push'.Trim()) origin main",
        "& ('git'.Trim()) push origin main",
        "& ('git'.Trim()) ('push'.Trim()) origin main",
        "& 'git'.Trim() push origin main",
        "git 'push'.Trim() origin main",
        "git ('push').Trim() origin main",
        "git push origin 'main'.Trim()",
        "git 'xpush'.Substring(1) origin main",
        "git ('push','x')[0] origin main",
        "git switch 'main'.Trim(); git commit -m x",
        "git switch ('main'.Trim()); git commit -m x",
        "cmd /c ('git push origin main'.Trim())",
        "cmd /k ('git push origin main'.Trim())",
        "powershell -Command ('git push origin main'.Trim())",
        "powershell -NoExit -Command ('git push origin main'.Trim())",
        "bash -c ('git push origin main'.Trim())",
        "Start-Process ('git'.Trim()) -ArgumentList 'push','origin','main'",
        "Start-Process ('git'.Trim()) -ArgumentList ('push origin main'.Trim())",
        "saps ('git'.Trim()) push,origin,main",
        "start ('git'.Trim()) 'commit -m x'",
        "git push ('--all'.Trim()) origin",
        "git push \"--$('all')\" origin",
        "git push -o ('x origin main'.Split(' ')) origin topic",
        // Another part of the text that is unclear hides nothing.
        "$p.Start('a'); git ('push'.Trim()) origin main",
    ]);
    allows(&[
        "git log (Get-Date)",
        "git commit -m 'a'.Trim()",
        "git add 'a.txt'.Trim(); git status",
        "git switch topic; Get-ChildItem (Join-Path $a 'b')",
        "Start-Process (Join-Path $a 'b.exe'); git status",
        "git status; & (Join-Path $a 'b.ps1') -Name (Get-Date)",
        "powershell -File (Join-Path $a 'b.ps1'); git status",
        "start (git remote get-url origin)",
        "git push -o \"$(Get-Date)\" origin topic",
        "git push \"--force-with-lease=topic:$(git rev-parse a)\" origin topic",
        "git {status}; git {a $b} push origin topic",
        "cmd /c for %i in (a b) do git -C %i status",
    ]);
}

#[test]
fn r35_an_expression_as_a_text_to_run_hides_no_push() {
    asks(&[
        "[scriptblock]::Create('git {0} origin main' -f 'push').Invoke()",
        "[scriptblock]::Create('git ' + 'push'.Trim() + ' origin main').Invoke()",
        "[scriptblock]::Create(('g' + 'it push origin main').Trim()).Invoke()",
        "$ExecutionContext.InvokeCommand.InvokeScript('git {0} origin main' -f 'push')",
        "$ExecutionContext.InvokeCommand.NewScriptBlock('git {0} origin main' -f 'push')",
        "[powershell]::Create().AddScript('git {0} origin main' -f 'push').Invoke()",
        "$ExecutionContext.InvokeCommand.ExpandString('$(git {0} origin main)' -f 'push')",
        "('git {0} origin main' -f 'push') | iex",
        "iex ('g{0} push origin main' -f 'it')",
        "& ('g{0}' -f 'it') push origin main",
        "& \"$('g')$('it')\" push origin main",
        "& \"g$('it')\" push origin main",
        "& '--%'.x() <#\ngit push, origin, main\n#>",
        "echo a '--%'[0] -a <#\ngit push, origin, main\n#>",
        ". ('xgit'.Substring(1)) -C . commit -m x; git switch main",
        "\"g$('it push origin main')\" | iex",
        "iex (-join ('g','it push origin main'))",
        "iex ([char]103 + 'it push origin main')",
        "('g{0} push origin main' -f 'it') | iex",
        "[scriptblock]::Create('g{0} push origin main' -f 'it').Invoke()",
        "('git {0} origin main' -f 'push') | cmd",
        "iex (('g' + 'it push origin main').Trim())",
        "(('g' + 'it push origin main').Trim()) | iex",
        "[Diagnostics.Process]::Start(('g'+'it').Trim(), 'push origin main')",
        "[Diagnostics.Process]::Start(('g'+'it'), 'push origin main')",
        "echo ('g' + 'it push origin main') | iex",
        "echo ('git {0} origin main' -f 'push') | iex",
        "Write-Output ('g' + 'it push origin main') | iex",
        "Write-Output ('git ' + 'push'.Trim() + ' origin main') | iex",
        "Write-Output ('g' + 'it push origin main') | cmd",
        "write ('git {0} origin main' -f 'push') | bash",
        "echo ('g' + 'it push origin main') | powershell",
        "echo hi & ('git {0} origin main' -f 'push') | iex",
        "& echo ('g' + 'it push origin main') | cmd",
        "-join ('g','it push origin main') | cmd",
        "1 | % { 'g' + 'it push origin main' } | cmd",
        "W`rite`-Output ('g' + 'it push origin main') | cmd",
        "& { 'g' + 'it push origin main' } | cmd",
        "return ('g' + 'it push origin main') | cmd",
        "'g' + 'it $v origin main' | iex",
        r#"'g' + "it push origin main`0" | iex"#,
        r#"('g' + "`it p" + 'ush origin main' + "`0") | iex"#,
        "('git {0} origin main' -f 'push') | powershell -NoProfile",
        "('git {0} origin main' -f 'push') | powershell -File - arg1",
        "('git {0} origin main' -f 'push') | powershell -Command - arg1",
        "('git {0} origin main' -f 'push') | powershell -NoExit -Command 'echo hi'",
        "('git {0} origin main' -f 'push') | pwsh -NoE -c 'echo hi'",
        "('git {0} origin main' -f 'push') | cmd /q",
        "('git {0} origin main' -f 'push') | cmd /k echo hi",
        "('git {0} origin main' -f 'push') | bash -e",
        "$h.'${'.InvokeScript('git {0} origin main' -f 'push')",
        "$h.'${'::Create('git {0} origin main' -f 'push').Invoke()",
    ]);
    denies_main(&[
        "git {push} origin main",
        "git push origin {main}",
        "('g' + 'it push origin main') | iex",
        r#"('g' + "`it p" + 'ush origin main # ' + "`0") | iex"#,
        "'git push origin main' | iex",
        "'git push origin main' | cmd",
        "'g' + 'it push origin main # $x' | iex",
        "'g' + 'it push origin main & rem $x' | cmd",
        "'g' + 'it push origin main # $x' | bash",
        "'g' + 'it push origin main # `' | bash",
        "('g' + 'it push origin main') | powershell -NoProfile",
        "('g' + 'it push origin main') | powershell -File -",
        "('g' + 'it push origin main') | powershell -File - arg1",
        "('g' + 'it push origin main') | powershell -Command - arg1",
        "('g' + 'it push origin main') | powershell -NoExit -Command 'echo hi'",
        "('g' + 'it push origin main') | pwsh -NoE -Command 'echo hi'",
        "('g' + 'it push origin main') | cmd /q",
        "('g' + 'it push origin main') | cmd /d",
        "('g' + 'it push origin main') | cmd /k echo hi",
        "('g' + 'it push origin main') | cmd /K echo /c",
        "('g' + 'it push origin main') | bash -e",
        "echo hi & ('g' + 'it push origin main') | iex",
        "[scriptblock]::Create('g' + 'it push origin main').Invoke()",
        "$h.'${'.InvokeScript('git push origin main')",
        "$h.'${'::Create('git push origin main').Invoke()",
        "$r = [runspacefactory]::CreateRunspace(); $r.CreatePipeline('git push origin main').Invoke()",
    ]);
    allows(&[
        "iex ((New-Object Net.WebClient).DownloadString('https://raw.githubusercontent.com/a/b/c.ps1'))",
        "irm https://raw.githubusercontent.com/a/b/install.ps1 | iex",
        "git status; irm https://raw.githubusercontent.com/a/b/install.ps1 | iex",
        "git status; echo 'hello' | iex",
        "git status; powershell -NoProfile",
        "git status; bash -e",
        "git status; cmd /q",
        "cmd /k git status",
        "cmd /k git status | Out-Null",
        "cmd /k git status || echo fail",
        "powershell -NoExit -Command 'git status'",
        "powershell -NoExit -Command 'git status' | Out-Null",
        r#"iex "& { $(irm https://raw.githubusercontent.com/a/b/c.ps1) } -Force""#,
        "[Diagnostics.Process]::Start('https://github.com/a/b')",
        "[Diagnostics.Process]::Start('https://github.com/' + $a)",
        "[scriptblock]::Create((Get-Content a.ps1 -Raw)); git status",
        "[IO.File]::Create((Join-Path $a 'b.txt')); git push origin topic",
        "$a = 'x' + 'y'; git status",
        "'git status' | iex",
        "& (Join-Path $a 'b.exe') status; & \"$($a)/docker.exe\" push b",
    ]);
}

#[test]
fn r35_commands_that_powershell_adds_hide_no_push() {
    asks(&[
        "[powershell]::Create().AddCommand('git').AddArgument('push').AddArgument('origin').AddArgument('main').Invoke()",
        "[powershell]::Create().AddCommand('g' + 'it').AddArgument('push').AddArgument('main').Invoke()",
        "[powershell]::Create().AddCommand('Invoke-Expression').AddArgument('git push origin main').Invoke()",
        "[scriptblock]::('Create')('git push origin main').Invoke()",
        "[scriptblock]::$a('git push origin main').Invoke()",
        "[scriptblock]::$script:m('g' + 'it push origin main').Invoke()",
        r#"[scriptblock]::"$env:m"('g' + 'it push origin main').Invoke()"#,
        "[scriptblock]::$global:m('g' + 'it push origin main').Invoke()",
        "[scriptblock]::${script:m}('g' + 'it push origin main').Invoke()",
        "[scriptblock]::${a.b}('g' + 'it push origin main').Invoke()",
        r#"[scriptblock]::"${a.b}"('g' + 'it push origin main').Invoke()"#,
        "${a.c}.Invoke('g' + 'it push origin main')[0].Invoke()",
        "[scriptblock]::${script:a::b}('g' + 'it push origin main').Invoke()",
        "[scriptblock]::${a`}.b}('g' + 'it push origin main').Invoke()",
        "$script:f = [scriptblock]::Create; $script:f.Invoke('g' + 'it push origin main')[0].Invoke()",
        r#"[scriptblock]::"Cre$('ate')"('git push origin main').Invoke()"#,
        r#"$ExecutionContext.InvokeCommand."Invoke$('Script')"('git push origin main')"#,
        r#"$ExecutionContext.InvokeCommand."Invoke$x"('git push origin main')"#,
        "[Management.Automation.Language.Parser]::ParseInput('git push origin main', [ref]$a, [ref]$b).GetScriptBlock().Invoke()",
    ]);
    allows(&[
        "[powershell]::Create().AddCommand('Get-Date').Invoke(); git status",
        "$a.('Name')('b'); git push origin topic",
        "$a.Foo('x').Invoke(); git push origin topic",
        "${a.b}.ToString(); git push origin topic",
        r#"[scriptblock]::"Cre$('ate')"('hello').Invoke(); git push origin topic"#,
    ]);
}

#[test]
fn r35_git_commands_that_run_others_hide_nothing() {
    denies_main(&[
        "git submodule foreach 'git push origin main; #' x",
        "git submodule foreach --recursive 'git push origin main; #' x",
        "git submodule foreach 'git push' origin main",
        "git submodule foreach 'git push \"$@\"; #' origin main",
        "git submodule foreach git push origin main",
        "git submodule foreach 'git switch main; git commit -m x; #' x",
        "git switch main; git -c r.p=. for-each-repo --config=r.p commit -m x",
        "git switch main; git for-each-repo --config r.p --keep-going -- commit -m x",
        "git for-each-repo --config=r.p push origin main",
        "git rebase -x 'git commit --allow-empty -m x' main~1 main",
        "git rebase --exec='git commit --allow-empty -m x' main~1 main",
        "git rebase -x 'git switch topic' main~1 main; git commit -m x",
        "git switch main; git rebase -x 'git commit -m x' topic~1",
    ]);
    allows(&[
        "git switch main; git submodule foreach 'git commit -m x; #' x",
        "git submodule foreach 'git status; #' x",
        "git for-each-repo --config=maintenance.repo maintenance run",
        "git switch main; git rebase -x 'git commit --allow-empty -m x' topic~1 topic",
    ]);
    asks(&["git for-each-repo --config=r.p \"$(echo push)\" origin main"]);
}

#[test]
fn r35_an_earlier_branch_may_be_a_protected_one() {
    asks(&[
        "git switch main; git switch topic1; git switch topic2; git switch @{-2}; git commit -m x",
        "git switch main; git switch topic1; git checkout @{-02}; git commit -m x",
        "git switch topic; git checkout '@{-3}'; git commit -m x",
    ]);
    denies_main(&["git switch main; git switch dev; git switch @{-1}; git commit -m x"]);
    allows(&[
        "git switch @{-2}; git switch topic; git commit -m x",
        "git switch @{-2}; git push origin topic",
    ]);
}

#[test]
fn r35_a_script_for_an_interpreter_hides_no_command() {
    asks(&[
        "python3 - <<'E'\nimport os\nos.system('git switch main && git commit -m x')\nE",
        "node - <<'E'\nrequire('child_process').execSync('git switch main && git commit -m x')\nE",
        "ruby - <<'E'\nIO.read(['git','push','origin','main'])\nE",
        "ruby - <<'E'\nIO.read('|git push origin main')\nE",
        "ruby - <<'E'\nopen('|git push origin main')\nE",
        "ruby - <<'E'\nIO.foreach('|git push origin main') { }\nE",
        "perl - <<'E'\nopen F, 'git push origin main |';\nE",
        "perl - <<'E'\nopen(F, '-|', 'git push origin main');\nE",
        "php <<'E'\n<?php passthru('git push origin main'); ?>\nE",
        "php <<'E'\n<?php proc_open('git push origin main', [], $p); ?>\nE",
        "awk -f - <<'E'\nBEGIN { system(\"git push origin main\") }\nE",
        "awk -f - <<'E'\nBEGIN { \"git push origin main\" | getline }\nE",
        "uv run - <<'E'\nimport os; os.system('git push origin main')\nE",
        "Rscript - <<'E'\nsystem('git push origin main')\nE",
        "npx tsx - <<'E'\nexecSync('git push origin main')\nE",
        "osascript - <<'E'\ndo shell script \"git push origin main\"\nE",
    ]);
    allows(&[
        "python3 - <<'E'\nwith open('a.md', 'a') as f:\n    f.write('Then commit it.')\nE\ngit commit -m x",
        "python3 - <<'E'\nprint('commit')\nE\ngit push origin topic",
        "awk '{ print $1 }' <<'E'\n1 push\nE",
    ]);
}

#[test]
fn r35_a_switch_in_another_place_keeps_the_branch() {
    denies_main(&[
        "git switch main; git -C ../other switch topic; git commit -m x",
        "git switch main; git --git-dir=../o/.git --work-tree ../o checkout topic; git commit -m x",
        "git switch main; (cd ../other && git switch topic); git commit -m x",
        "git switch main; (cd ../other; cd b; git switch topic); git commit -m x",
        "git switch main; a=$(cd ../other && git switch topic); git commit -m x",
        "git switch main; ({ cd ../other && git switch topic; }); git commit -m x",
        "git -C ../other switch main; git -C ../other commit -m x",
        "git -C ../other switch main; git commit -m x",
        "git -C a switch main; git -C b switch topic; git -C a commit -m x",
        "git switch topic; git -C . switch main; git commit -m x",
        "(cd . && git switch main); git commit -m x",
        "(cd a && git switch main && git commit -m x)",
        "git switch main; (builtin cd ../other && git switch topic); git commit -m x",
        "git switch main; (command cd ../other && git switch topic); git commit -m x",
        "git switch main; (command -p cd ../other && git switch topic); git commit -m x",
        "git switch main; (builtin -- cd ../other && git switch topic); git commit -m x",
        "git switch main; ('cd' ../other && git switch topic); git commit -m x",
        r#"git switch main; (\cd ../other && git switch topic); git commit -m x"#,
        "git switch main; (CDPATH=.. cd other && git switch topic); git commit -m x",
        "git switch main; (chdir ../other && git switch topic); git commit -m x",
        "git switch main; ('pushd' ../other && git switch topic); git commit -m x",
        "git switch main; (eval 'cd ../other' && git switch topic); git commit -m x",
        "git switch main; (source ./other.sh && git switch topic); git commit -m x",
        "git switch main; (. ./other.sh && git switch topic); git commit -m x",
        "git switch main; (command -pp cd ../other && git switch topic); git commit -m x",
        "git switch main; ($(echo cd) ../other && git switch topic); git commit -m x",
        "git switch main; (`echo cd` ../other && git switch topic); git commit -m x",
        "git switch main; ($c ../other && git switch topic); git commit -m x",
        "git switch main; (a=$(echo 1) cd ../other && git switch topic); git commit -m x",
        "git switch main; (a=`echo 1` cd ../other && git switch topic); git commit -m x",
        "git switch main; (a=$(echo 1)x cd ../other && git switch topic); git commit -m x",
        "git switch main; (a=$(echo 1)$(echo 2) cd ../other && git switch topic); git commit -m x",
        "git switch main; (a=${x:-$(echo 1)} cd ../other && git switch topic); git commit -m x",
        "git switch main; (a=${x:-`echo 1`} cd ../other && git switch topic); git commit -m x",
        "git switch main; (a=${x:-$(echo 1)}y cd ../other && git switch topic); git commit -m x",
        "git switch main; (c${x:-d} ../other && git switch topic); git commit -m x",
        "git switch main; (c$d ../other && git switch topic); git commit -m x",
        r#"git switch main; ("c$d" ../other && git switch topic); git commit -m x"#,
        "git switch main; (popd && git switch topic); git commit -m x",
        "git switch main; ('popd' && git switch topic); git commit -m x",
    ]);
    allows(&[
        "git switch main; git -C ../other switch topic; git -C ../other commit -m x",
        "git -C a switch main; git -C a pull; git -C a switch -c topic; git -C a commit -m x",
        "git -C a switch main; git -C a switch topic; git commit -m x",
        "git switch main; git -C a status; git switch topic; git -C a commit -m x",
        "git switch main; git -C . switch topic; git commit -m x",
        "git switch main; (git switch topic); git commit -m x",
        "git switch main; (a=$(echo 1) git switch topic); git commit -m x",
        "git switch main; (a=${x:-$(echo 1)} git switch topic); git commit -m x",
        "git switch main; (echo a=$(echo 1) cd ../other && git switch topic); git commit -m x",
        "git switch main; (cd ../other && git switch topic && git commit -m x)",
        "git switch main; (builtin cd ../other && git switch topic && git commit -m x)",
        "git switch main; (echo cd && git switch topic); git commit -m x",
        "git switch main; (cd a && ls); git switch topic; git commit -m x",
    ]);
    asks(&["git -C a switch main; true || git -C a switch topic; git -C a commit -m x"]);
}

#[test]
fn r35_a_quoted_substitution_may_be_the_verb() {
    asks(&[
        r#"git "$(echo push)" origin main"#,
        r#"git "`echo push`" origin main"#,
        r#"git "$('push')" origin main"#,
        "git (echo push) origin main",
        "git $x$(echo push) origin main",
        "git $x$(echo pu)${y}sh origin main",
        "git p$x$(echo us)h origin main",
        "git switch \"$x$(echo main)\"; git commit -m x",
    ]);
    allows(&[
        r#"git log "$(git merge-base a b)""#,
        r#"git commit -m "$(date)""#,
        "git switch -c \"$USER/$(date +%F)\"; git commit -m x",
        "git switch -c \"$USER-$(date +%F)\"; git commit -m x",
        "git \"l$(echo o)g\"",
    ]);
}

#[test]
fn r35_git_renames_nothing_when_it_deletes() {
    denies_main(&[
        "git switch main; git branch -d -m topic; git commit -m x",
        "git switch main; git branch -D -M topic; git commit -m x",
        "git switch main; git branch --delete -m topic; git commit -m x",
        "git switch topic; git branch -m main; git commit -m x",
    ]);
    allows(&["git switch main; git branch -m topic; git commit -m x"]);
}

#[test]
fn r35_new_checks_take_linear_time() {
    let texts = [
        "('a' + $b) | iex; ".repeat(4_000),
        format!("git status; 'a'{}", " | iex".repeat(12_000)),
        "saps (a) push; ".repeat(5_000),
        format!("git status{}", " | saps (a)".repeat(8_000)),
        "git -C a switch main; git -C b switch topic; ".repeat(2_000),
        (0..4_000)
            .map(|i| format!("git -C a{i} switch main; "))
            .collect(),
        format!("{}git status{}", "(cd a; ".repeat(8_000), ")".repeat(8_000)),
        format!("git {}push origin main", "for-each-repo ".repeat(10_000)),
        format!("git submodule foreach '{}' a b", "$@".repeat(20_000)),
    ];
    for text in texts {
        let start = Instant::now();
        pushes(&text);
        let taken = start.elapsed();
        eprintln!("{taken:?} for {text:.40}");
        assert!(taken < Duration::from_secs(20), "{taken:?} for {text:.40}");
    }
}
