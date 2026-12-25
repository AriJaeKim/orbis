//! Thirty-seventh review round regressions: overlapping PowerShell dot-calls, GNU sed bracket
//! expression bounds, PowerShell reflection member lookups, and Git environment variable parsing
//! (`Set-Item`/`New-Item` named parameters and Bash `+=` appends). Parser inputs only: no command,
//! file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, branches_with, coded, denied};
use super::command_regressions_r5::branch_decision;
use super::shell::inspect;
use super::{config, evaluate, BRANCHES, COMMANDS};
use serde_json::{json, Value};

const DESTRUCTIVE: &str = "hardline-destructive";

fn eval_guard(module: &str, tool: &str, cmd: &str) -> Value {
    let doc = if module == COMMANDS {
        json!({"enabled": true, "modules": {(COMMANDS): {"enabled": true}}})
    } else {
        json!({"enabled": true, "modules": {(BRANCHES): {
            "enabled": true, "branches": ["main"], "action": "deny"
        }}})
    };
    let cfg = config(&doc, module).unwrap();
    let event = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": tool,
        "tool_input": {"command": cmd}
    });
    let raw = evaluate(module, &cfg, &event).unwrap();
    serde_json::from_str(&raw).unwrap()
}

#[test]
fn overlapping_powershell_dot_calls_do_not_panic_and_keep_deny() {
    let remove = r".(.'a'); Remove-Item -Recurse -Force C:\";
    let push = ".(.'a'); git push --force origin main";

    let cmd_out = eval_guard(COMMANDS, "PowerShell", remove);
    assert_eq!(cmd_out["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        cmd_out["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("hardline-windows"),
        "{cmd_out}"
    );

    let branch_out = eval_guard(BRANCHES, "PowerShell", push);
    assert_eq!(
        branch_out["hookSpecificOutput"]["permissionDecision"],
        "deny"
    );

    // Nested dot-calls still expand the inner command across passes without panicking.
    denied(
        &[
            remove,
            r".(.'a'.(.'b')); Remove-Item -Recurse -Force C:\",
            r".(.'Remove-Item' -Recurse -Force C:\)",
        ],
        true,
    );
    branches_with(
        "PowerShell",
        "deny",
        &[
            push,
            ".(.'a'.(.'b')); git push --force origin main",
            ".(.'git' push --force origin main)",
        ],
    );
}

#[test]
fn sed_bracket_classes_and_closing_delimiter_do_not_bypass() {
    let alpha_rm = "sed 's/[[:alpha:]/]/#/; sQ.*Qrm -rf /Qe' <<<a";
    let alpha_push = "sed 's/[[:alpha:]/]/#/; sQ.*Qgit push --force origin mainQe' <<<a";
    let close_push = "sed 's][a]]#]; sQ.*Qgit push --force origin mainQe' <<<a";
    let close_rm = "sed 's][a]]#]; sQ.*Qrm -rf /Qe' <<<a";

    coded(DESTRUCTIVE, &[alpha_rm, close_rm], false);
    branches("deny", &[alpha_push, close_push]);

    allowed(
        &[
            "sed 's/[[:alpha:]/]/#/g' f",
            "sed 's][a]]#]' f",
            "sed 's/[]/]/x/g' f",
            "sed 's/[^]]/x/g' f",
        ],
        false,
    );
}

#[test]
fn powershell_reflection_member_lookups_are_flagged_by_both_guards() {
    let reflect_rm =
        r"[scriptblock].GetMethod('Create',[type[]]@([string])).Invoke($null,@('r'+'i -r -fo C:\')).Invoke()";
    let reflect_push =
        "[scriptblock].GetMethod('Create',[type[]]@([string])).Invoke($null,@('g'+'it p'+'ush --force origin main')).Invoke()";

    for cmd in [
        reflect_rm,
        r"[scriptblock].GetMethods()[0].Invoke($null,@('r'+'i -r -fo C:\'))",
        r"[scriptblock].GetMember('Create')[0].Invoke($null,@('r'+'i -r -fo C:\'))",
        "[scriptblock].GetMembers()",
        r"[scriptblock].InvokeMember('Create','Public,Static,InvokeMethod',$null,$null,@('r'+'i -r -fo C:\'))",
        "[Activator]::CreateInstance([type]'System.Diagnostics.Process')",
        "[System.Activator]::CreateInstance([type]'System.Diagnostics.Process')",
        "$t.GetMethod('Create')",
        "$t.InvokeMember('Create',0,$null,$null,$args)",
    ] {
        assert!(
            inspect(cmd, None, true).is_some(),
            "shell guard allowed reflection command: {cmd:?}"
        );
    }

    for cmd in [
        reflect_push,
        "$t.GetMethod('Create')",
        "$t.InvokeMember('Create',0,$null,$null,$args)",
        "[Activator]::CreateInstance([type]'System.Diagnostics.Process')",
        "[System.Activator]::CreateInstance([type]'System.Diagnostics.Process')",
    ] {
        assert_ne!(
            branch_decision("PowerShell", cmd),
            "allow",
            "branch guard allowed reflection command: {cmd:?}"
        );
    }

    // Standard pipeline cmdlet `Get-Member` stays allowed.
    allowed(&["Get-ChildItem | Get-Member"], true);
    branches_with("PowerShell", "allow", &["Get-ChildItem | Get-Member"]);
}

#[test]
fn git_env_settings_handle_ps_named_params_and_bash_append() {
    // PowerShell common parameter before `-Value` and `New-Item -Path env: -Name ... -Value ...`.
    denied(
        &[
            "Set-Item env:GIT_SSH_COMMAND -ErrorAction SilentlyContinue -Value 'rm -rf /'; git ls-remote ssh://x/y",
            "Set-Item env:GIT_SSH_COMMAND -ea SilentlyContinue -Value:'rm -rf /'; git ls-remote ssh://x/y",
            "New-Item -Path env: -Name GIT_SSH_COMMAND -Value 'rm -rf /'; git ls-remote ssh://x/y",
            r"New-Item -Name GIT_SSH_COMMAND -Path env:\ -Value 'rm -rf /'; git ls-remote ssh://x/y",
        ],
        true,
    );
    branches_with(
        "PowerShell",
        "deny",
        &[
            "Set-Item env:GIT_SSH_COMMAND -ErrorAction SilentlyContinue -Value 'git push --force origin main'; git ls-remote ssh://x/y",
            "New-Item -Path env: -Name GIT_SSH_COMMAND -Value 'git push --force origin main'; git ls-remote ssh://x/y",
        ],
    );

    // Bash `+=` append on Git command variables and `--config-env` variables.
    coded(
        DESTRUCTIVE,
        &[
            "GIT_SSH_COMMAND='rm -rf '; GIT_SSH_COMMAND+='/'; export GIT_SSH_COMMAND; git ls-remote ssh://x/y",
            "GIT_SSH_COMMAND='rm'; GIT_SSH_COMMAND+=' -rf /'; export GIT_SSH_COMMAND; git ls-remote ssh://x/y",
            "X='rm -rf '; X+='/'; export X; git --config-env=core.sshCommand=X ls-remote ssh://x/y",
        ],
        false,
    );
    branches(
        "deny",
        &[
            "GIT_SSH_COMMAND='git push --force '; GIT_SSH_COMMAND+='origin main'; export GIT_SSH_COMMAND; git ls-remote ssh://x/y",
            "X='git push --force '; X+='origin main'; export X; git --config-env=core.sshCommand=X ls-remote ssh://x/y",
        ],
    );

    // Appending to an unset variable fails closed (non-ALLOW).
    for cmd in [
        "GIT_SSH_COMMAND+='/'; export GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        "X+='/'; export X; git --config-env=core.sshCommand=X ls-remote ssh://x/y",
    ] {
        assert!(inspect(cmd, None, false).is_some(), "{cmd:?}");
        assert_ne!(branch_decision("Bash", cmd), "allow", "{cmd:?}");
    }

    // Benign PowerShell and Bash env assignments remain allowed.
    allowed(
        &[
            "Set-Item env:FOO -ErrorAction SilentlyContinue -Value bar",
            "New-Item -Path env: -Name FOO -Value bar",
            "New-Item -Path env: -Name GIT_SSH_COMMAND -Value 'ssh -v'; git fetch",
        ],
        true,
    );
    allowed(
        &[
            "GIT_SSH_COMMAND='ssh -i '; GIT_SSH_COMMAND+='key'; export GIT_SSH_COMMAND; git fetch",
            "X='ssh '; X+='-v'; export X; git --config-env=core.sshCommand=X ls-remote a",
            "PATH+=':/usr/local/bin'; git status",
        ],
        false,
    );
}
