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

#[test]
fn ps_drive_switch_aliases_abbreviations_and_spaced_colons_do_not_bypass() {
    denied(
        &[
            "Set-Item -vb -Value 'rm -rf /' -Path env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
            "Set-Item -db -Value 'rm -rf /' -Path env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
            "Set-Item -cf -Value 'rm -rf /' -Path env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
            "Set-Item -wi -Value 'rm -rf /' -Path env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
            "Set-Item -UseTransaction -Value 'rm -rf /' -Path env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
            "Set-Item -UnknownSwitch -Value 'rm -rf /' -Path env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
            "New-Item -n GIT_SSH_COMMAND -Path env: -Value 'rm -rf /'; git ls-remote ssh://x/y",
            "New-Item -Name: GIT_SSH_COMMAND -Path env: -Value: 'rm -rf /'; git ls-remote ssh://x/y",
            "Set-Item -Value: 'rm -rf /' env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        ],
        true,
    );
    branches_with(
        "PowerShell",
        "deny",
        &[
            "Set-Item -vb -Value 'git push --force origin main' -Path env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
            "New-Item -n GIT_SSH_COMMAND -Path env: -Value 'git push --force origin main'; git ls-remote ssh://x/y",
            "Set-Item -Value: 'git push --force origin main' env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        ],
    );
    allowed(
        &[
            "Set-Item -vb -Value 'ssh -v' -Path env:GIT_SSH_COMMAND; git fetch",
            "New-Item -n GIT_SSH_COMMAND -Path env: -Value 'ssh -v'; git fetch",
            "Set-Item -Value: 'ssh -v' env:GIT_SSH_COMMAND; git fetch",
            "Set-Content -NoNewline -Path env:FOO -Value bar",
        ],
        true,
    );
}

#[test]
fn git_env_append_after_live_value_cap_overflow_fails_closed() {
    let overflow_rm = concat!(
        "GIT_SSH_COMMAND=1; GIT_SSH_COMMAND=2; GIT_SSH_COMMAND=3; GIT_SSH_COMMAND=4; ",
        "GIT_SSH_COMMAND=5; GIT_SSH_COMMAND=6; GIT_SSH_COMMAND=7; GIT_SSH_COMMAND=8; ",
        "GIT_SSH_COMMAND='rm'; GIT_SSH_COMMAND+=' -rf /'; export GIT_SSH_COMMAND; ",
        "git ls-remote ssh://x/y"
    );
    let overflow_push = concat!(
        "GIT_SSH_COMMAND=1; GIT_SSH_COMMAND=2; GIT_SSH_COMMAND=3; GIT_SSH_COMMAND=4; ",
        "GIT_SSH_COMMAND=5; GIT_SSH_COMMAND=6; GIT_SSH_COMMAND=7; GIT_SSH_COMMAND=8; ",
        "GIT_SSH_COMMAND='git push --force '; GIT_SSH_COMMAND+='origin main'; ",
        "export GIT_SSH_COMMAND; git ls-remote ssh://x/y"
    );
    for cmd in [overflow_rm, overflow_push] {
        assert!(
            inspect(cmd, None, false).is_some(),
            "shell guard allowed overflowed append: {cmd:?}"
        );
        assert_ne!(
            branch_decision("Bash", cmd),
            "allow",
            "branch guard allowed overflowed append: {cmd:?}"
        );
    }

    // Benign assignments within MAX_VALUES (8) with a safe append stay allowed.
    let benign = concat!(
        "GIT_SSH_COMMAND='ssh -1'; GIT_SSH_COMMAND='ssh -2'; GIT_SSH_COMMAND='ssh -3'; ",
        "GIT_SSH_COMMAND='ssh -4'; GIT_SSH_COMMAND='ssh -5'; GIT_SSH_COMMAND='ssh -6'; ",
        "GIT_SSH_COMMAND='ssh -7'; GIT_SSH_COMMAND='ssh -i '; GIT_SSH_COMMAND+='key'; ",
        "export GIT_SSH_COMMAND; git fetch"
    );
    allowed(&[benign], false);
    branches("allow", &[benign]);
}

#[test]
fn powershell_r38_reflection_and_variable_activator_are_flagged_by_both_guards() {
    let cases = [
        "$a = [Activator]; $a::CreateInstance([type]'System.Diagnostics.Process')",
        "$a = [Activator]; $a::('Create'+'Instance')($t)",
        "$a::CreateInstance($t)",
        "$t.FindMembers('Method', 'Public,Static', $null, 'Create')",
        "[scriptblock].FindMembers('Method', 'Public,Static', $null, 'Create')",
        "$t.GetConstructor([type[]]@([string]))",
        "$t.GetConstructors()",
        "$t.GetRuntimeMethod('Create', [type[]]@([string]))",
        "$t.GetRuntimeMethods()",
    ];
    for cmd in cases {
        assert!(
            inspect(cmd, None, true).is_some(),
            "shell guard allowed r38 reflection command: {cmd:?}"
        );
        assert_ne!(
            branch_decision("PowerShell", cmd),
            "allow",
            "branch guard allowed r38 reflection command: {cmd:?}"
        );
    }
}

#[test]
fn ps_drive_r39_switch_colon_pre_positional_valued_dash_and_double_dash() {
    let rm_cases = [
        "Set-Item env:GIT_SSH_COMMAND -Confirm: 0 'rm -rf /'; git ls-remote ssh://x/y",
        "Set-Item 'rm -rf /' -Path env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        "Set-Item 'rm -rf /' -Path:env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        "Set-Item env:GIT_SSH_COMMAND -ErrorVariable '-e' 'rm -rf /'; git ls-remote ssh://x/y",
        "Set-Item env:GIT_SSH_COMMAND -- 'rm -rf /'; git ls-remote ssh://x/y",
    ];
    denied(&rm_cases, true);

    let push_cases = [
        concat!(
            "Set-Item env:GIT_SSH_COMMAND -Confirm: 0 ",
            "'git push --force origin main'; git ls-remote ssh://x/y"
        ),
        concat!(
            "Set-Item 'git push --force origin main' -Path env:GIT_SSH_COMMAND; ",
            "git ls-remote ssh://x/y"
        ),
        concat!(
            "Set-Item env:GIT_SSH_COMMAND -ErrorVariable '-e' ",
            "'git push --force origin main'; git ls-remote ssh://x/y"
        ),
        concat!(
            "Set-Item env:GIT_SSH_COMMAND -- ",
            "'git push --force origin main'; git ls-remote ssh://x/y"
        ),
    ];
    branches_with("PowerShell", "deny", &push_cases);

    let benign = [
        "Set-Item env:GIT_SSH_COMMAND -Confirm: 0 'ssh -v'; git fetch",
        "Set-Item 'ssh -v' -Path env:GIT_SSH_COMMAND; git fetch",
        "Set-Item env:GIT_SSH_COMMAND -ErrorVariable '-e' 'ssh -v'; git fetch",
        "Set-Item env:GIT_SSH_COMMAND -- 'ssh -v'; git fetch",
    ];
    allowed(&benign, true);
    branches_with("PowerShell", "allow", &benign);
}

#[test]
fn git_special_vars_r39_overflowed_append_fails_closed() {
    let git_cfg_params = concat!(
        "GIT_CONFIG_PARAMETERS=1; GIT_CONFIG_PARAMETERS=2; GIT_CONFIG_PARAMETERS=3; ",
        "GIT_CONFIG_PARAMETERS=4; GIT_CONFIG_PARAMETERS=5; GIT_CONFIG_PARAMETERS=6; ",
        "GIT_CONFIG_PARAMETERS=7; GIT_CONFIG_PARAMETERS=8; ",
        "GIT_CONFIG_PARAMETERS=\"'core.sshCommand'='rm\"; ",
        "GIT_CONFIG_PARAMETERS+=\" -rf /'\"; export GIT_CONFIG_PARAMETERS; ",
        "git ls-remote ssh://x/y"
    );
    let git_cfg_key = concat!(
        "GIT_CONFIG_KEY_0=1; GIT_CONFIG_KEY_0=2; GIT_CONFIG_KEY_0=3; ",
        "GIT_CONFIG_KEY_0=4; GIT_CONFIG_KEY_0=5; GIT_CONFIG_KEY_0=6; ",
        "GIT_CONFIG_KEY_0=7; GIT_CONFIG_KEY_0=8; ",
        "GIT_CONFIG_KEY_0='core.ssh'; GIT_CONFIG_KEY_0+='Command'; ",
        "GIT_CONFIG_VALUE_0='rm -rf /'; GIT_CONFIG_COUNT=1; ",
        "export GIT_CONFIG_KEY_0 GIT_CONFIG_VALUE_0 GIT_CONFIG_COUNT; ",
        "git ls-remote ssh://x/y"
    );
    let git_cfg_val = concat!(
        "GIT_CONFIG_KEY_0='core.sshCommand'; ",
        "GIT_CONFIG_VALUE_0=1; GIT_CONFIG_VALUE_0=2; GIT_CONFIG_VALUE_0=3; ",
        "GIT_CONFIG_VALUE_0=4; GIT_CONFIG_VALUE_0=5; GIT_CONFIG_VALUE_0=6; ",
        "GIT_CONFIG_VALUE_0=7; GIT_CONFIG_VALUE_0=8; ",
        "GIT_CONFIG_VALUE_0='rm'; GIT_CONFIG_VALUE_0+=' -rf /'; ",
        "GIT_CONFIG_COUNT=1; export GIT_CONFIG_KEY_0 GIT_CONFIG_VALUE_0 GIT_CONFIG_COUNT; ",
        "git ls-remote ssh://x/y"
    );
    let tar_opts = concat!(
        "TAR_OPTIONS=1; TAR_OPTIONS=2; TAR_OPTIONS=3; TAR_OPTIONS=4; ",
        "TAR_OPTIONS=5; TAR_OPTIONS=6; TAR_OPTIONS=7; TAR_OPTIONS=8; ",
        "TAR_OPTIONS='--checkpoint=1 --checkpoint-action=exec=rm'; ",
        "TAR_OPTIONS+=' -rf /'; export TAR_OPTIONS; tar -cf a.tar b"
    );
    let viminit = concat!(
        "VIMINIT=1; VIMINIT=2; VIMINIT=3; VIMINIT=4; ",
        "VIMINIT=5; VIMINIT=6; VIMINIT=7; VIMINIT=8; ",
        "VIMINIT='!rm'; VIMINIT+=' -rf /'; export VIMINIT; vim f"
    );
    let exinit = concat!(
        "EXINIT=1; EXINIT=2; EXINIT=3; EXINIT=4; ",
        "EXINIT=5; EXINIT=6; EXINIT=7; EXINIT=8; ",
        "EXINIT='!rm'; EXINIT+=' -rf /'; export EXINIT; ex f"
    );

    for cmd in [
        git_cfg_params,
        git_cfg_key,
        git_cfg_val,
        tar_opts,
        viminit,
        exinit,
    ] {
        assert!(
            inspect(cmd, None, false).is_some(),
            "shell guard allowed overflowed special var: {cmd:?}"
        );
        assert_ne!(
            branch_decision("Bash", cmd),
            "allow",
            "branch guard allowed overflowed special var: {cmd:?}"
        );
    }

    // Benign appends within MAX_VALUES remain allowed.
    let benign = [
        "TAR_OPTIONS='-v'; TAR_OPTIONS+=' -z'; export TAR_OPTIONS; tar -cf a.tar b",
        "VIMINIT='set nu'; VIMINIT+=' | set ts=4'; export VIMINIT; vim f",
    ];
    allowed(&benign, false);
    branches("allow", &benign);
}

#[test]
fn powershell_r39_obfuscated_reflection_reaches_with_names_and_reflect() {
    let cases = [
        r#"$a::"Cr`eateInstance"($t)"#,
        r#"$a::"Create`Instance"($t)"#,
        "$a::('Cr'+'eateInstance')($t)",
        r#"$t."Find`Members"('Method', 'Public,Static', $null, 'Create')"#,
        "$t.('Find'+'Members')('Method', 'Public,Static', $null, 'Create')",
        r#"$t."Get`Constructors"()"#,
        "$t.('Get'+'Constructors')()",
        r#"$t."Get`RuntimeMethods"()"#,
        "$t.('Get'+'RuntimeMethods')()",
    ];
    for cmd in cases {
        assert!(
            super::ps_members::reading(cmd).1,
            "ps_members::reading missed r39 obfuscated reflection: {cmd:?}"
        );
        assert!(
            inspect(cmd, None, true).is_some(),
            "shell guard allowed r39 obfuscated reflection: {cmd:?}"
        );
        assert_ne!(
            branch_decision("PowerShell", cmd),
            "allow",
            "branch guard allowed r39 obfuscated reflection: {cmd:?}"
        );
    }

    // Non-reflection quoted/concatenated member calls do not trigger reflection unknown in
    // `ps_members::reading`, and ordinary literal method calls stay allowed.
    let benign = ["'hello'.ToString()", "'hello'.Trim()"];
    allowed(&benign, true);
    branches_with("PowerShell", "allow", &benign);
    assert!(!super::ps_members::reading(r#"'hello'."ToString"()"#).1);
    assert!(!super::ps_members::reading("'hello'.('Trim')()").1);
}

#[test]
fn ps_drive_r39_unicode_double_dash_target_alias_and_comma_env_paths() {
    let rm_cases = [
        // Unicode double-dash end-of-parameters.
        "Set-Item env:GIT_SSH_COMMAND \u{2013}\u{2013} 'rm -rf /'; git ls-remote ssh://x/y",
        "Set-Item env:GIT_SSH_COMMAND \u{2014}\u{2014} 'rm -rf /'; git ls-remote ssh://x/y",
        "Set-Item env:GIT_SSH_COMMAND -\u{2013} 'rm -rf /'; git ls-remote ssh://x/y",
        "Set-Item env:GIT_SSH_COMMAND \u{2015}\u{2015} 'rm -rf /'; git ls-remote ssh://x/y",
        // New-Item -Target alias (and abbreviation -ta) for -Value.
        "New-Item -Path env: -Name GIT_SSH_COMMAND -Target 'rm -rf /'; git ls-remote ssh://x/y",
        "New-Item -Path env: -Name GIT_SSH_COMMAND -ta 'rm -rf /'; git ls-remote ssh://x/y",
        "New-Item env:GIT_SSH_COMMAND -Target:'rm -rf /'; git ls-remote ssh://x/y",
        "New-Item -Path env: -Name GIT_SSH_COMMAND -t File -Target 'rm -rf /'; git ls-remote ssh://x/y",
        // Comma-separated env: path arrays (with and without spaces, and pre-positional value).
        "Set-Item env:GIT_SSH_COMMAND,env:FOO 'rm -rf /'; git ls-remote ssh://x/y",
        "Set-Item env:FOO,env:GIT_SSH_COMMAND 'rm -rf /'; git ls-remote ssh://x/y",
        "Set-Item env:GIT_SSH_COMMAND, env:FOO 'rm -rf /'; git ls-remote ssh://x/y",
        "Set-Item env:FOO, env:GIT_SSH_COMMAND 'rm -rf /'; git ls-remote ssh://x/y",
        "Set-Item 'rm -rf /' -Path env:FOO, env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        "Set-Item 'rm -rf /' -LiteralPath env:FOO, env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        "Set-Item 'rm -rf /' -PSPath env:FOO, env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        "Set-Item 'rm -rf /' -Path:env:FOO, env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
        "Set-Item 'rm -rf /' -Path env:GIT_SSH_COMMAND, env:FOO; git ls-remote ssh://x/y",
        "Set-Item 'rm -rf /' -Path env:FOO,env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
    ];
    denied(&rm_cases, true);

    let push_cases = [
        concat!(
            "Set-Item env:GIT_SSH_COMMAND \u{2013}\u{2013} ",
            "'git push --force origin main'; git ls-remote ssh://x/y"
        ),
        concat!(
            "Set-Item env:GIT_SSH_COMMAND \u{2014}\u{2014} ",
            "'git push --force origin main'; git ls-remote ssh://x/y"
        ),
        concat!(
            "Set-Item env:GIT_SSH_COMMAND -\u{2013} ",
            "'git push --force origin main'; git ls-remote ssh://x/y"
        ),
        concat!(
            "New-Item -Path env: -Name GIT_SSH_COMMAND -Target ",
            "'git push --force origin main'; git ls-remote ssh://x/y"
        ),
        concat!(
            "New-Item -Path env: -Name GIT_SSH_COMMAND -ta ",
            "'git push --force origin main'; git ls-remote ssh://x/y"
        ),
        concat!(
            "Set-Item env:GIT_SSH_COMMAND,env:FOO ",
            "'git push --force origin main'; git ls-remote ssh://x/y"
        ),
        concat!(
            "Set-Item env:GIT_SSH_COMMAND, env:FOO ",
            "'git push --force origin main'; git ls-remote ssh://x/y"
        ),
        concat!(
            "Set-Item 'git push --force origin main' -Path env:FOO, env:GIT_SSH_COMMAND; ",
            "git ls-remote ssh://x/y"
        ),
        concat!(
            "Set-Item 'git push --force origin main' -LiteralPath env:FOO, env:GIT_SSH_COMMAND; ",
            "git ls-remote ssh://x/y"
        ),
        concat!(
            "Set-Item 'git push --force origin main' -PSPath env:FOO, env:GIT_SSH_COMMAND; ",
            "git ls-remote ssh://x/y"
        ),
    ];
    branches_with("PowerShell", "deny", &push_cases);

    let benign = [
        "Set-Item env:GIT_SSH_COMMAND \u{2013}\u{2013} 'ssh -v'; git fetch",
        "Set-Item env:GIT_SSH_COMMAND \u{2014}\u{2014} 'ssh -v'; git fetch",
        "Set-Item env:GIT_SSH_COMMAND -\u{2013} 'ssh -v'; git fetch",
        "New-Item -Path env: -Name GIT_SSH_COMMAND -Target 'ssh -v'; git fetch",
        "New-Item -Path env: -Name GIT_SSH_COMMAND -t File -Value 'ssh -v'; git fetch",
        "New-Item -Path env: -Name GIT_SSH_COMMAND -Type File -Value 'ssh -v'; git fetch",
        "Set-Item env:GIT_SSH_COMMAND,env:FOO 'ssh -v'; git fetch",
        "Set-Item env:GIT_SSH_COMMAND, env:FOO 'ssh -v'; git fetch",
        "Set-Item 'ssh -v' -Path env:FOO, env:GIT_SSH_COMMAND; git fetch",
        "Set-Item 'ssh -v' -LiteralPath env:FOO, env:GIT_SSH_COMMAND; git fetch",
    ];
    allowed(&benign, true);
    branches_with("PowerShell", "allow", &benign);
}

#[test]
fn powershell_r39_block_comments_stored_reflection_and_subexpr_members() {
    let flagged = [
        // Block comments before obfuscated member names (USED runs on stripped text).
        "$t.<#x#>('Get'+'Method')('Create')",
        "$a::<#x#>('Cr'+'eateInstance')($t)",
        "$t<#x#>.('Find'+'Members')('Method', 'Public,Static', $null, 'Create')",
        r#"$a::<#x#>"Cr`eateInstance"($t)"#,
        "$t.<#x#>('Get'+'Constructors')()",
        "$a::<#x#>Create('rm -rf /')",
        // Stored reflection / scriptblock method groups at expression/statement boundaries.
        "$m = $t.('Get'+'Method'); $m.Invoke('Create')",
        r#"$m = $t."Get`Method"; $m.Invoke('Create')"#,
        "$m = $t.$('Get'+'Method'); $m.Invoke('Create')",
        "$m = $a::('Cr'+'eateInstance'); $m.Invoke($t)",
        "$m = $a::$('Cr'+'eateInstance')",
        "$m = ($t.('Find'+'Members'))",
        "$m = [scriptblock]::('Cr'+'eate'); $m.Invoke('rm -rf /')",
        "$m = [scriptblock]::$('Cr'+'eate')",
        // $(...) subexpression and ${...} braced variable member names.
        "$t.$('Get'+'Method')('Create')",
        "$a::$('Cr'+'eateInstance')($t)",
        "$t.$('Find'+'Members')('Method', 'Public,Static', $null, 'Create')",
        "$a::${m}($t)",
    ];
    for cmd in flagged {
        assert!(
            super::ps_members::reading(cmd).1,
            "ps_members::reading missed r39 bypass: {cmd:?}"
        );
        assert!(
            inspect(cmd, None, true).is_some(),
            "shell guard allowed r39 bypass: {cmd:?}"
        );
        assert_ne!(
            branch_decision("PowerShell", cmd),
            "allow",
            "branch guard allowed r39 bypass: {cmd:?}"
        );
    }

    // Direct $(...) and ${...} scriptblock calls also resolve and deny inner payloads.
    denied(
        &[
            "[scriptblock]::$('Cr'+'eate')('rm -rf /')",
            "[scriptblock]::${m}('rm -rf /')",
        ],
        true,
    );
    branches_with(
        "PowerShell",
        "deny",
        &[
            "[scriptblock]::$('Cr'+'eate')('git push --force origin main')",
            "[scriptblock]::${m}('git push --force origin main')",
        ],
    );

    // Benign non-reflection member accesses stay allowed and do not mark unknown.
    let benign = [
        "Write-Output $obj.$prop",
        "Write-Output $type::$field",
        "Write-Output $obj.<#x#>Length",
        "'hello'.Length",
        "'hello'.<#x#>ToString()",
        "'hello'.('Length')",
        "[string]::Empty",
        "[string]::('Emp'+'ty')",
    ];
    allowed(&benign, true);
    branches_with("PowerShell", "allow", &benign);
    for expr in [
        "$obj.$prop",
        "$type::$field",
        "'hello'.('Length')",
        "'hello'.$('ToString')()",
        "[string]::('Emp'+'ty')",
    ] {
        assert!(
            !super::ps_members::reading(expr).1,
            "ps_members::reading falsely marked benign access unknown: {expr:?}"
        );
    }
}
