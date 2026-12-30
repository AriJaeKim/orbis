#![forbid(unsafe_code)]
use super::*;
use crate::guards::{config, evaluate, ALLOW, COMMANDS};
use serde_json::{json, Value};

fn decision(tool: &str, cmd: &str) -> Value {
    let cfg = config(&json!({"enabled":true,"modules":{"guard_commands":{
        "enabled":true,"on_error":"allow","rules":[{"id":"publish","pattern":"deploy prod","action":"deny"}]
    }}}),COMMANDS).unwrap();
    let event = json!({"hook_event_name":"PreToolUse","tool_name":tool,"tool_input":{"command":cmd},"cwd":"/src/orbis"});
    serde_json::from_str(&evaluate(COMMANDS, &cfg, &event).unwrap()).unwrap()
}

fn check(tool: &str, cmd: &str, action: &str, code: &str) {
    let out = &decision(tool, cmd)["hookSpecificOutput"];
    assert_eq!(out["permissionDecision"], action, "{cmd:?}");
    assert!(
        out["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains(&format!("guard_commands:{code}]")),
        "{out}"
    );
}

#[test]
fn ordinary_commands() {
    for cmd in [
        "git status && cargo test",
        "git show HEAD^",
        "echo '\u{2764}\u{fe0f}'",
        "git diff HEAD^^",
        "git rev-parse HEAD^{tree}",
        "git log main^..feature",
        r#"rg "^fn main" src"#,
        r"Get-ChildItem .\x86\bin",
        r"ls \\srv\x64share\file",
        r"echo don\'t",
        "ls # don't",
        r"cat \x72m \162m \u0072m \U0000002eorbis/config.json",
        "Get-Content C:\\users\\example\\x86\\file.txt",
        "echo 'iex; cmd /c del grants.md'",
        "rg -e '^foo' src",
        "cat ~/.fleet-watch/config.json",
        "Get-Content C:\\Users\\example\\orbis\\daemon\\daemon.lock",
        "pwsh -NoProfile -Command 'Get-Date'",
        "echo hello > out.txt",
        "bash -c 'echo ok'",
        "printf '%s' '你好'",
        "echo 'rm .fleet-watch/hooks-config.json'",
        "git commit -m 'fix hooks'",
    ] {
        assert_eq!(
            decision("Bash", cmd),
            serde_json::from_str::<Value>(ALLOW).unwrap(),
            "{cmd}"
        );
    }
    assert_eq!(inspect("rm config.json", Some("/tmp/project"), false), None);
    assert_eq!(
        inspect("rm /tmp/config.json", Some("/src/orbis"), false),
        None
    );
}

#[test]
fn powershell_literals() {
    for cmd in [
        r#"$x -match "^a""#,
        "Write-Output \"a\x60tb\"",
        "Write-Output a\x60tb",
        "@'\r\ndon't\r\n'@",
    ] {
        assert_eq!(
            decision("PowerShell", cmd),
            serde_json::from_str::<Value>(ALLOW).unwrap(),
            "{cmd}"
        );
    }
}

#[test]
fn repository_edits() {
    for cwd in ["/src/orbis", "/src/claude-usage-watch", "/src/fleet-watch"] {
        for cmd in [
            "rm src/hooks/useFoo.ts",
            "cp config.example.json config.json",
            "cargo test 2>&1 | tee target/fw-hooks/log.txt",
            "cp pre-commit scripts/pre-commit",
            "rm rust/crates/fw-hooks/src/guards.rs",
            "rm daemon/daemon.lock",
            "echo x>config.json",
        ] {
            assert_eq!(inspect(cmd, Some(cwd), false), None, "{cwd}: {cmd}");
        }
    }
}

#[test]
fn budget_does_not_override_denies() {
    let pad = " ".repeat(60_000);
    for (cmd, reason) in [
        ("deploy prod", "publish"),
        (
            "python tools/coach_lessons.py approve L1",
            "coach-owner-decision",
        ),
    ] {
        check("Bash", &format!("{cmd}{pad}"), "deny", reason);
        check("Bash", &format!("{pad}{cmd}"), "deny", reason);
    }
    let half = " ".repeat(30_000);
    check(
        "Bash",
        &format!("{half}python tools/coach_lessons.py approve L1{half}"),
        "deny",
        "coach-owner-decision",
    );
}

#[test]
fn review_does_not_override_control_denies() {
    check(
        "Bash",
        "rm ~/.fleet-watch/hooks-config.json; echo '",
        "deny",
        "self_repo_guard",
    );
    check("Bash", "echo '", "ask", "shell-syntax");
    for prefix in [
        "git log HEAD^^",
        "echo $'x'",
        "iex $x",
        "cmd /c dir",
        "echo \u{200b}",
        "pwsh -enc RwBlAHQALQBEAGEAdABlAA==",
    ] {
        check(
            "Bash",
            &format!("{prefix}; rm ~/.fleet-watch/hooks-config.json"),
            "deny",
            "self_repo_guard",
        );
    }
}

#[test]
fn each_limit_and_shared_wrapper_work() {
    for cmd in [
        "🦀".repeat(BYTES / 4 + 1),
        "a".repeat(STEPS + 1),
        "a ".repeat(TOKENS + 1),
        ";".repeat(TOKENS + 1),
        "$(".repeat(NESTING + 1),
        format!("echo \"{}\"", "$(".repeat(NESTING + 1)),
        "eval ".repeat(6) + "date",
        format!("bash -c '{}'", "a".repeat(STEPS / 2)),
    ] {
        check("Monitor", &cmd, "ask", "ParserBudgetExceeded");
    }
    for cmd in [
        "🦀".repeat(BYTES / 4),
        "a".repeat(STEPS),
        "a ".repeat(TOKENS),
        "(".repeat(NESTING) + &")".repeat(NESTING),
    ] {
        assert_eq!(inspect(&cmd, None, false), None);
    }
}

#[test]
fn invisible_ranges() {
    check(
        "PowerShell",
        "@'\ntext\u{e0001}\n'@",
        "ask",
        "invisible-control",
    );
    for c in [
        '\u{e0000}',
        '\u{e007f}',
        '\u{2028}',
        '\u{2029}',
        '\u{fe00}',
        '\u{fe0f}',
        '\u{e0100}',
        '\u{e01ef}',
        '\u{200b}',
        '\u{200d}',
        '\u{202e}',
        '\u{2066}',
        '\u{feff}',
    ] {
        check("Bash", &format!("r{c}m -rf x"), "ask", "invisible-control");
        check(
            "PowerShell",
            &format!("tool --fo{c}rce"),
            "ask",
            "invisible-control",
        );
    }
}

#[test]
fn encoded_words_and_paths() {
    // Decoding now establishes a protected write, which outranks escape review.
    check(
        "Bash",
        r"rm $'\u002e'fleet-watch/config.json",
        "deny",
        "self_repo_guard",
    );
    for cmd in [
        r"$'\x72m' file",
        r"r$'\155' file",
        r"printf '\x72m'",
        r"echo -e '\162m'",
        r"printf \u0072m",
        r"echo -e \U0000002e",
    ] {
        check("Bash", cmd, "ask", "shell-escape");
    }
}

#[test]
fn windows_indirection_and_separators() {
    check("Bash", "echo \"\x60date\x60\"", "ask", "windows-evasion");
    for cmd in [
        "c^md /c foo",
        "cmd.exe /d /s /Cecho",
        "cmd /c echo test ^& whoami",
        "cmd /q/c dir",
        "start cmd /c dir",
        "Invoke-Command ([scriptblock]::Create($x))",
        "icm ([scriptblock]::Create($x))",
        "pwsh \u{2013}enc RwBlAHQALQBEAGEAdABlAA==",
        "pwsh \u{2014}enc RwBlAHQALQBEAGEAdABlAA==",
        "pwsh \u{2015}enc RwBlAHQALQBEAGEAdABlAA==",
        "echo ok\r\nIeX $x",
        "Get-Content file | Invoke-Expression",
        "i\x60ex $x",
        "pwsh -Command 'iex $x'",
        "powershell.exe -NoProfile -EncodedCommand RwBlAHQALQBEAGEAdABlAA==",
        "pwsh -enc RwBlAHQALQBEAGEAdABlAA==",
        "pwsh -E RwBlAHQALQBEAGEAdABlAA==",
    ] {
        check("PowerShell", cmd, "ask", "windows-evasion");
    }
}

#[test]
fn write_targets_and_wrappers() {
    for cmd in [
        "sudo rm -rf ~/.fleet-watch/hooks",
        "echo x>~/.fleet-watch/config.json",
        "ls # don't\nrm ~/.claude/settings.json",
        "rm ~/.claude/settings.json:stream",
        "echo x >> .collab/ref/grants.md",
        "Set-Content C:\\Users\\example\\.fleet-watch\\daemon\\hooks_toggles.json false",
        "sh -c 'rm ~/.fleet-watch/daemon/daemon.lock'",
        "tee ~/.claude/c-watchdog/hooks-guard-config.json",
        "del grants_approved.sha256",
        "taskkill /IM fw-daemon.exe",
        "env A=b rm ~/.fleet-watch/config.json",
        "rm grant?.md",
        "rm .collab/ref/grant?.md",
        "rm .collab/ref/grant[s].md",
        "rm ~/.fleet-watch/hooks*",
        "sed -Ei 's/a/b/' ~/.claude/settings.json",
        "nohup ln -s x ~/.fleet-watch/tools/run",
        "time dd if=x of=.collab/ref/grants.md",
        "time -p rm ~/.fleet-watch/tools/sample",
        "busybox install x ~/.fleet-watch/tools/worker",
        "del .collab/ref/grants.md::$DATA",
        "del grants_approved.sha256:stream",
    ] {
        check("Monitor", cmd, "deny", "self_repo_guard");
    }
    assert_eq!(
        inspect("cd ~/.fleet-watch && rm config.json", None, false),
        Some(Finding::SelfRepo)
    );
}

#[test]
fn existing_denies_win_over_review() {
    check("Bash", "deploy prod; iex $x", "deny", "publish");
    check(
        "PowerShell",
        "pwsh -enc invalid!",
        "deny",
        "coach-owner-decision",
    );
}

#[test]
fn a_false_comment_hides_no_owner_decision() {
    for blank in ["\r", "\u{c}", "\u{85}"] {
        check(
            "Bash",
            &format!("echo a{blank}#; python tools/coach_lessons.py approve L1"),
            "deny",
            "coach-owner-decision",
        );
    }
}
