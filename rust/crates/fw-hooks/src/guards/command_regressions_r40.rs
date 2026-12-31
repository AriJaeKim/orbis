//! Fortieth review round: long chains of wrappers, and `cmd` with words before `/c`. Parser inputs
//! only: no command, file, or network operations.
#![forbid(unsafe_code)]

use super::command_regressions_r14::{allowed, branches, branches_with, coded, denied};
use super::command_regressions_r5::branch_decision;
use super::shell::{inspect, Finding};
use std::time::{Duration, Instant};

/// The hook is stopped after this time.
const HOOK_LIMIT: Duration = Duration::from_secs(5);
const WRAPPERS: [&str; 6] = ["env ", "nohup ", "nice ", "xargs ", "sudo ", "env A=1 "];

#[test]
fn long_wrapper_chains_have_a_bounded_cost() {
    for wrapper in WRAPPERS {
        for count in [1000, 1250, 2000, 4000] {
            for ps in [false, true] {
                let text = wrapper.repeat(count) + "ls";
                let start = Instant::now();
                let found = inspect(&text, Some("/src/example"), ps);
                let shell = start.elapsed();
                branch_decision(if ps { "PowerShell" } else { "Bash" }, &text);
                let taken = start.elapsed();
                println!("{wrapper}x{count} ps={ps}: {shell:?} {taken:?}");
                let expected = Some(Finding::ParserBudgetExceeded);
                assert_eq!(found, expected, "{wrapper}x{count} ps={ps}");
                assert!(taken < HOOK_LIMIT, "{taken:?} {wrapper}x{count} ps={ps}");
            }
        }
    }
}

#[test]
fn long_wrapper_chains_keep_denials() {
    for wrapper in WRAPPERS {
        for count in [10, 100, 1000, 2000] {
            let chain = wrapper.repeat(count);
            let text = format!("{chain}rm -rf /");
            coded("hardline-destructive", &[&text], false);
            let text = format!("{chain}rm -rf .collab/ref");
            denied(&[&text], false);
            let text = format!("{chain}git push --force origin main");
            branches("deny", &[&text]);
        }
    }
}

#[test]
fn ordinary_wrapper_chains_stay_allowed() {
    let files = "a.txt ".repeat(3000);
    let long = format!("env nohup nice xargs ls {files}");
    let deep = "env ".repeat(100) + "ls";
    allowed(&["env nohup nice ls", &long, &deep], false);
}

#[test]
fn cmd_reads_its_switch_after_other_words() {
    let pushes = [
        "cmd --% /c git push origin main",
        "cmd.exe --% /d /s /c \"git push origin main\"",
        "cmd -x /c git push origin main",
    ];
    branches("deny", &pushes);
    branches_with("PowerShell", "deny", &pushes);
    for ps in [false, true] {
        denied(
            &[
                r"cmd --% /c rd /s /q C:\",
                r"cmd.exe --% /d /s /c 'rd /s /q C:\'",
                r"cmd -x /c rd /s /q C:\",
            ],
            ps,
        );
    }
    branches(
        "allow",
        &["cmd --% /c git status", "cmd -x /c git push origin topic"],
    );
}
