//! Thirty-fourth review round, PowerShell: repeated text, groups of methods, names in lower case, the
//! function drive, and splatted tables. Parser inputs only: no command, file, or network operations.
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

/// No guard has a finding.
fn free(texts: &[&str]) {
    allowed(texts, true);
    branches_with("PowerShell", "allow", texts);
}

/// No guard allows the texts.
fn held(texts: &[&str]) {
    flagged(texts);
    for text in texts {
        assert_ne!(branch_decision("PowerShell", text), "allow", "{text:?}");
    }
}

/// The shell guard does not allow the texts.
fn flagged(texts: &[&str]) {
    for text in texts {
        assert!(inspect(text, None, true).is_some(), "{text:?}");
    }
}

/// The branch guard has no finding. The shell guard asks about each of these since earlier rounds.
fn unflagged(texts: &[&str]) {
    branches_with("PowerShell", "allow", texts);
}

#[test]
fn computed_text_can_repeat_and_escape() {
    runs(&[
        "[scriptblock]::Create('' * 1 + 'CMDA' * 1 + ' CMDB').Invoke()",
        "iex ('CMDA' * 1 + ' CMDB')",
        "& ('CMDA' * 1) CMDB",
    ]);
    pushes(&[
        "[scriptblock]::Create('g' * 1 + 'it p' + 'ush --force origin ma' + 'in').Invoke()",
        "[scriptblock]::Create(\"g`it p`ush --force origin main\").Invoke()",
    ]);
    held(&[
        "('git' * 1 + ' push') | iex",
        "[scriptblock]::Create(\"g`it p`ush --force origin m`ain\").Invoke()",
        "[scriptblock]::Create('g' * $n).Invoke()",
        "[scriptblock]::Create('g'.Foo()).Invoke()",
    ]);
    free(&[
        "\"a\" * 20",
        "[scriptblock]::Create('Get-Date').Invoke()",
        "git log --format=\"%h`t%s\"",
    ]);
}

#[test]
fn a_method_can_be_a_value_with_its_own_invoke() {
    runs(&[
        "[scriptblock]::Create.Invoke('CMD').Invoke()",
        "([scriptblock])::Create('CMD').Invoke()",
        "[ scriptblock ]::Create('CMD').Invoke()",
        "[scriptblock]::(('Cre'+'ate'))('CMD').Invoke()",
        "[scriptblock]::('Create'.ToString())('CMD').Invoke()",
        "[powershell]::Create().AddScript.Invoke('CMD').Invoke()",
        "[powershell]::Create().('Add'+'Script')('CMD').Invoke()",
        "$t=[scriptblock]; $t::Create('CMD').Invoke()",
    ]);
    held(&[
        "$m=[scriptblock]::Create; $m.Invoke('git push').Invoke()",
        "[Diagnostics.Process]::Start.Invoke('cmd', '/c rd /s /q C:\\')",
    ]);
    unflagged(&["[System.IO.File]::Create($p)"]);
    free(&[
        "[powershell]::Create()",
        "[Diagnostics.Process]::GetCurrentProcess().Id",
    ]);
}

#[test]
fn names_of_the_environment_ignore_case() {
    runs(&[
        "$env:git_ssh_command='CMD'; git ls-remote ssh://x/y",
        "$env:git_config_count=1; $env:git_config_key_0='core.fsmonitor'; $env:git_config_value_0='CMD'; git status",
        "$env:git_pager='CMD'; git log",
        "Git -c core.fsmonitor='CMD' status",
        "[Environment]::SetEnvironmentVariable('GIT_PAGER','CMD'); git log",
    ]);
    free(&["$env:git_pager='cat'; git log"]);
}

#[test]
fn a_repeated_text_can_name_a_program() {
    flagged(&[
        "(New-Object -ComObject WScript.Shell).Run('cmd /c ' + 'rd ' * 1 + '/s /q C:\\')",
        "(New-Object -ComObject WScript.Shell).Run($x)",
        "$alias:zz = 'r' + $x; zz -r -fo C:\\",
    ]);
    held(&[
        "$alias:zz = 'g' + $x; zz push --force origin main",
        "(New-Object -ComObject WScript.Shell).Run('git ' + $x)",
    ]);
    runs(&["$alias:zz = 'CMDA' * 1; zz CMDB"]);
    pushes(&["$alias:zz = 'g' * 1 + 'it'; zz push --force origin main"]);
    unflagged(&["$t.Run($x)"]);
}

#[test]
fn the_function_drive_holds_code() {
    runs(&[
        "$function:f='CMD'; f",
        "'CMD' | Set-Content function:f; f",
        "Set-Item function:f 'CMD'; f",
        "Set-Item -Path function:f -Value 'CMD'; f",
        "cd function:; sc f 'CMD'; f",
        "'CMDA' | Set-Content alias:x; x CMDB",
    ]);
    held(&[
        "$function:f = $x; f",
        "$x | Set-Content function:x; x",
        "$x | Set-Content alias:x; x -r -fo C:\\",
    ]);
    free(&[
        "function f { Get-ChildItem }; f",
        "Get-Content function:f",
        "Get-Content alias:ls",
        "'x' | Set-Content a.txt",
    ]);
}

#[test]
fn start_process_can_get_a_table() {
    runs(&["$a=@{FilePath='cmd';ArgumentList='/c CMD'}; Start-Process @a"]);
    held(&[
        "Start-Process @a",
        "$a=@{}; $a.FilePath='cmd'; Start-Process @a",
    ]);
    free(&[
        "$p=@{FilePath='notepad';ArgumentList='a.txt'}; Start-Process @p",
        "$p=@{Uri='https://x';Method='Get'}; Invoke-RestMethod @p",
        "Start-Process notepad",
    ]);
}
