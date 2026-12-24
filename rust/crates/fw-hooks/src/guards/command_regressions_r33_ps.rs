//! Thirty-third review round, PowerShell: computed text for `iex` and `[scriptblock]::Create`,
//! commands of .NET objects, the alias drive, and computed command names. Parser inputs only: no
//! command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches_with, denied};
use super::command_regressions_r5::branch_decision;
use super::shell::inspect;

const REMOVE: &str = "ri -r -fo C:\\";
const FORCED: &str = "git push --force origin main";

/// The templates with the command for `CMD`, or its first word for `CMDA` and the rest for `CMDB`.
fn fill(templates: &[&str], command: &str) -> Vec<String> {
    let (first, rest) = command.split_once(' ').unwrap();
    let filled = |text: &&str| {
        let text = text.replace("CMDA", first).replace("CMDB", rest);
        text.replace("CMD", command)
    };
    templates.iter().map(filled).collect()
}

/// Every guard denies the commands in each of the templates.
fn runs(templates: &[&str]) {
    let (remove, forced) = (fill(templates, REMOVE), fill(templates, FORCED));
    denied(&remove.iter().map(String::as_str).collect::<Vec<_>>(), true);
    pushes(&forced.iter().map(String::as_str).collect::<Vec<_>>());
}

fn pushes(texts: &[&str]) {
    branches_with("PowerShell", "deny", texts);
}

/// The branch guard asks about the texts.
fn asks(texts: &[&str]) {
    branches_with("PowerShell", "ask", texts);
}

/// No guard has a finding.
fn free(texts: &[&str]) {
    allowed(texts, true);
    branches_with("PowerShell", "allow", texts);
}

/// The branch guard has no finding. The shell guard asks about each of these since earlier rounds.
fn unflagged(texts: &[&str]) {
    branches_with("PowerShell", "allow", texts);
}

#[test]
fn a_script_block_can_come_from_computed_text() {
    runs(&[
        "[scriptblock]::Create(('CMDA','CMDB' -join ' ')).Invoke()",
        "[scriptblock]::Create('QQ'.Replace('QQ','CMD')).Invoke()",
        "[scriptblock]::Create('{0} {1}' -f 'CMDA','CMDB').Invoke()",
        "[scriptblock]::('Cre'+'ate')('CMD').Invoke()",
        "[scriptblock]::'Create'('CMD').Invoke()",
        "[ScriptBlock]::\"Create\"('CMD').Invoke()",
        "[scriptblock]::$m('CMD').Invoke()",
    ]);
}

#[test]
fn invoke_expression_can_have_a_module_name_and_computed_text() {
    runs(&[
        "Microsoft.PowerShell.Utility\\Invoke-Expression ('CMDA '+'CMDB')",
        "Invoke-Expression -Command:'CMD'",
        "iex -Command 'CMD'",
        "iex ('CMDA','CMDB' -join ' ')",
        "iex (\"{0} CMDB\" -f 'CMDA')",
        "iex ([string]::Join(' ',('CMDA','CMDB')))",
        "iex ('xCMD'.Substring(1))",
    ]);
    pushes(&[
        "Microsoft.PowerShell.Utility\\Invoke-Expression ('gi'+'t push --force origin main')",
        "iex ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('Z2l0IHB1c2ggLS1mb3JjZSBvcmlnaW4gbWFpbg==')))",
    ]);
    // Text that is not constant is not known.
    let unknown = [
        "iex $x",
        "iex $x.Replace('a','b')",
        "& ([scriptblock]::Create($x))",
        "iex ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($x)))",
    ];
    asks(&unknown);
    for text in unknown {
        assert!(inspect(text, None, true).is_some(), "{text:?}");
    }
    unflagged(&["$a = 'x' + 'y'; Write-Host $a"]);
    free(&[
        "('a','b') -join ','",
        "Get-Content x | Select-String iex",
        "git log --grep iex foo",
    ]);
}

#[test]
fn objects_can_run_a_command() {
    runs(&[
        "[powershell]::Create().AddScript('CMD').Invoke()",
        "[powershell]::Create().AddScript('CMD').BeginInvoke()",
        "$ps=[powershell]::Create(); $ps.AddScript('CMD') | Out-Null; $ps.Invoke()",
        "$ExecutionContext.InvokeCommand.InvokeScript('CMD')",
        "$ExecutionContext.InvokeCommand.NewScriptBlock('CMD').Invoke()",
        "(New-Object -ComObject WScript.Shell).Run('CMD')",
        "$p=[Diagnostics.ProcessStartInfo]::new('CMDA','CMDB'); [Diagnostics.Process]::Start($p)",
    ]);
    pushes(&[
        "[powershell]::Create().AddCommand('git').AddArgument('push').AddArgument('--force').AddArgument('origin').AddArgument('main').Invoke()",
        "[Diagnostics.Process]::Start('git','push origin HEAD:main')",
    ]);
    denied(
        &[
            "[powershell]::Create().AddCommand('ri').AddArgument('C:\\').AddParameter('Recurse').Invoke()",
            "[System.Diagnostics.Process]::Start('cmd','/c rd /s /q C:\\')",
        ],
        true,
    );
    asks(&["$ps=[powershell]::Create(); [void]$ps.AddScript($x); $ps.Invoke()"]);
    free(&[
        "[powershell]::Create()",
        "[Diagnostics.Process]::GetCurrentProcess().Id",
    ]);
    unflagged(&["$t.Run($x)", "$x = @{FileName='a'}"]);
}

#[test]
fn an_alias_can_be_made_on_its_drive_or_from_computed_text() {
    runs(&[
        "cd alias:; si zz CMDA; zz CMDB",
        "pushd alias:; si zz CMDA; zz CMDB",
        "Set-Location alias:; ni zz -Value CMDA; zz CMDB",
    ]);
    pushes(&[
        "$alias:zz = 'g' + 'it'; zz push --force origin main",
        "$alias:zz = ('g','it') -join ''; zz push --force origin main",
        "sal zz ('g'+'it'); zz push --force origin main",
        "sal zz ('g{0}' -f 'it'); zz push --force origin main",
    ]);
    denied(
        &[
            "$alias:zz = 'r' + 'i'; zz -r -fo C:\\",
            "sal zz ('r'+'i'); zz -r -fo C:\\",
        ],
        true,
    );
    free(&["cd alias:", "cd C:\\x; ni foo rm"]);
}

#[test]
fn the_name_of_a_command_can_be_computed() {
    pushes(&[
        "& ('g' + 'it') push --force origin main",
        ". ('g'+'it') push --force origin main",
        "& (\"g\"+\"it\") push --force origin main",
    ]);
    denied(
        &[
            "& ('r' + 'i') -r -fo C:\\",
            ". \"$env:SystemRoot\\System32\\cmd.exe\" /c \"rd /s /q C:\\\"",
            "& \"$env:ComSpec\" /c \"rd /s /q C:\\\"",
        ],
        true,
    );
    let unknown = [
        "& ('g'+$x) push --force origin main",
        "& (gcm g*t) push --force origin main",
        "& (Get-Command git).Source push --force origin main",
        "& $x push --force origin main",
    ];
    asks(&unknown);
    for text in unknown {
        assert!(inspect(text, None, true).is_some(), "{text:?}");
    }
    free(&[
        ". \"$PSScriptRoot\\lib.ps1\"",
        ". \"$PSScriptRoot\\lib.ps1\" -Foo 1",
        ". $PROFILE",
    ]);
    unflagged(&[
        "& $python -m pip install x",
        "& (Join-Path $x 'y.exe') --version",
    ]);
}

#[test]
fn a_ref_can_come_from_the_environment_or_a_splat() {
    for text in [
        "$env:b='main'; git push origin \"HEAD:$env:b\"",
        "$env:b='main'; git push origin HEAD:$env:b",
        "$a='push','origin','HEAD:main'; git @a",
        "$a='push','--force','origin','main'; git @a",
    ] {
        assert_ne!(branch_decision("PowerShell", text), "allow", "{text:?}");
    }
    free(&[
        "git push origin HEAD:feature/x",
        "git show HEAD:$path",
        "git log '@{u}..HEAD'",
    ]);
}

#[test]
fn git_settings_of_the_environment_can_hold_a_command() {
    pushes(&["$env:GIT_PAGER = 'git push --force origin main'; git log"]);
    denied(
        &[
            "$env:GIT_SSH_COMMAND='rm -rf /'; git fetch",
            "git -c core.pager='rm -rf /' log",
        ],
        true,
    );
    unflagged(&[
        "$env:PAGER='cat'; git log",
        "$env:GIT_EDITOR = 'true'; git commit --amend",
    ]);
}
