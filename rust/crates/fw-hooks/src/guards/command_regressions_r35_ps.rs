//! Thirty-fifth review round, PowerShell: types that an expression names, paths on a drive that the text
//! makes, variables of Git, and a dot that touches the command. Parser inputs only: no command, file, or
//! network operations.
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

/// No guard allows the texts with a command that it knows in place of `CMD`.
fn held(texts: &[&str]) {
    for text in texts {
        flagged(&[&text.replace("CMD", REMOVE)]);
        let push = text.replace("CMD", "git push --force origin main");
        assert_ne!(branch_decision("PowerShell", &push), "allow", "{push:?}");
    }
}

/// The shell guard does not allow the texts.
fn flagged(texts: &[&str]) {
    for text in texts {
        assert!(inspect(text, None, true).is_some(), "{text:?}");
    }
}

/// The shell guard denies the texts.
fn removes(texts: &[&str]) {
    denied(texts, true);
}

#[test]
fn an_expression_can_name_the_type() {
    runs(&[
        "([type]('Script'+'Block'))::Create('CMD').Invoke()",
        "('Script'+'Block' -as [type])::Create('CMD').Invoke()",
        "[scriptblock]<#x#>::Create('CMD').Invoke()",
        "[scriptblock]::<#x#>Create('CMD').Invoke()",
        "$t=[type]('Script'+'Block'); $t::Create('CMD').Invoke()",
        "$t=[scriptblock]; $t::Create('CMD').Invoke()",
        "([type]'scriptblock')::Create('CMD').Invoke()",
        "([type]('Diagnostics.'+'Process'))::Start('cmd','/c CMD')",
    ]);
    held(&[
        "{}.GetType()::Create('CMD').Invoke()",
        "[scriptblock].GetMethod('Create',[type[]]@([string])).Invoke($null,@('CMD')).Invoke()",
    ]);
    free(&[
        "[System.IO.File]::Create('x.txt')",
        "[System.Diagnostics.Stopwatch]::StartNew()",
        "Get-ChildItem <# all #> -Recurse",
    ]);
}

#[test]
fn the_text_can_make_a_path_on_a_drive() {
    runs(&[
        "Set-Item -Path ('func'+'tion:f') -Value 'CMD'; f",
        "'CMD' | Set-Content ('func'+'tion:f'); f",
        "Set-Item ('func'+'tion:f') 'CMD'; f",
    ]);
    removes(&[
        "'rm' | Set-Content ('al'+'ias:x'); x -r -fo C:\\",
        "'ri' | Set-Content ('al'+'ias:x'); x -r -fo C:\\",
    ]);
    pushes(&[
        "'git' | Set-Content ('al'+'ias:x'); x push --force origin main",
        "Set-Item ('al'+'ias:x') git; x push --force origin main",
        "New-Item -Path ('al'+'ias:x') -Value git; x push --force origin main",
    ]);
    held(&[
        "Set-Item $p git; x push --force origin main",
        "$d='alias:'; Set-Item ($d+'x') git; x push --force origin main",
    ]);
    free(&[
        "Set-Content (Join-Path $a 'b.txt') 'x'",
        "Set-Content $path 'text'",
        "'x' | Set-Content $path",
        "New-Item -ItemType Directory -Path \"$root\\x\" -Force",
        "Set-Item env:FOO bar",
        "Set-Item -Path env:FOO -Value bar",
        "Set-Item \"env:$name\" $value",
        "Set-Location $x",
    ]);
}

#[test]
fn git_variables_can_be_items() {
    runs(&[
        "Set-Item env:git_ssh_command -Value 'CMD'; git ls-remote ssh://x/y",
        "Set-Item -Path env:git_ssh_command -value 'CMD'; git ls-remote ssh://x/y",
        "Set-Item -Path ('en'+'v:git_ssh_command') -Value 'CMD'; git ls-remote ssh://x/y",
        "Set-Item -LiteralPath env:GIT_SSH_COMMAND 'CMD'; git ls-remote ssh://x/y",
        "'CMD' | Set-Content env:GIT_SSH_COMMAND; git ls-remote ssh://x/y",
    ]);
}

#[test]
fn a_dot_can_touch_the_command() {
    runs(&[".'iex' 'CMD'", "ls; .'iex' 'CMD'", ".{ CMD }"]);
    removes(&[
        ".'Remove-Item' -Recurse -Force C:\\",
        ".('Remove-Item') -Recurse -Force C:\\",
    ]);
    pushes(&[".'git' push origin main", ".\"git\" push origin main"]);
    held(&[".$x push origin main"]);
    free(&[
        "& 'C:\\Program Files\\Git\\bin\\git.exe' status",
        ". $PROFILE",
        ". \"$PSScriptRoot\\lib.ps1\"",
        ".\\build.ps1 -Release",
        ".'C:\\x y\\tool.exe' arg",
    ]);
}
