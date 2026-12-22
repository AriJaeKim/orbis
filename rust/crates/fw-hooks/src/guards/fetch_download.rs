//! Download destinations and the files a later command would execute.
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/fetch_exec.py`.
#![forbid(unsafe_code)]

use super::{fetch_exec, windows_hardline as win};
use std::collections::HashSet;

pub(super) fn basename_clean(path: &str) -> String {
    let p = path
        .trim_matches(|c| matches!(c, '\'' | '"' | ')' | '`' | ';'))
        .replace('\\', "/");
    p.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// `-OutFile` and its unambiguous PowerShell abbreviations.
fn is_outfile_flag(lower: &str) -> bool {
    lower.len() >= 5 && "-outfile".starts_with(lower)
}

pub(super) fn record_downloads(exe: &str, args: &[String], targets: &mut HashSet<String>) {
    let mut explicit = false;
    let mut inferred = matches!(exe, "wget" | "aria2c");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let lower = a.to_ascii_lowercase();
        if exe == "curl"
            && (matches!(a.as_str(), "--remote-name" | "--remote-name-all")
                || (a.starts_with('-') && !a.starts_with("--") && a.contains('O')))
        {
            inferred = true;
            if !(a.starts_with('-') && !a.starts_with("--") && a.contains('o')) {
                continue;
            }
        }
        let path = if matches!(lower.as_str(), "--output-document" | "--output" | ">")
            || is_outfile_flag(&lower)
            || a == "-O"
            || (exe != "wget" && a == "-o")
        {
            it.next().map(String::as_str)
        } else if matches!(exe, "certutil" | "bitsadmin" | "start-bitstransfer")
            && !a.starts_with('-')
            && !a.contains("://")
        {
            Some(a.as_str())
        } else if let Some((key, value)) = lower.split_once(['=', ':']) {
            (is_outfile_flag(key) || matches!(key, "--output" | "--output-document"))
                .then_some(value)
        } else if a.starts_with('-') && !a.starts_with("--") {
            let flag = if exe == "wget" { 'O' } else { 'o' };
            a.split_once(flag).and_then(|(_, v)| {
                if v.is_empty() {
                    it.next().map(String::as_str)
                } else {
                    Some(v)
                }
            })
        } else {
            None
        };
        if let Some(path) = path {
            explicit = true;
            if path != "-" {
                targets.insert(basename_clean(path));
            }
        }
    }
    if inferred && !explicit {
        for url in args.iter().filter(|a| a.contains("://")) {
            targets.insert(basename_clean(url.split(['?', '#']).next().unwrap_or("")));
        }
    }
    targets.remove("");
}

/// Record files that receive fetched data from a pipe (`| tee f`, `| Set-Content f`, `| x > f`).
pub(super) fn record_piped_writes(exe: &str, args: &[String], targets: &mut HashSet<String>) {
    if exe == "tee" {
        targets.extend(
            args.iter()
                .take_while(|a| *a != ">")
                .filter(|a| !a.starts_with('-'))
                .map(|a| basename_clean(a)),
        );
    }
    if matches!(
        exe,
        "set-content" | "sc" | "add-content" | "ac" | "out-file" | "tee-object" | "tee"
    ) {
        targets.extend(
            win::ps_target_operands(args)
                .into_iter()
                .map(basename_clean),
        );
    }
    targets.extend(
        args.windows(2)
            .filter(|w| w[0] == ">")
            .map(|w| basename_clean(&w[1])),
    );
    targets.remove("");
}

pub(super) fn remote_installer(exe: &str, args: &[String]) -> bool {
    matches!(exe, "mshta" | "regsvr32" | "msiexec")
        && args.iter().any(|a| {
            let lower = a.to_ascii_lowercase();
            lower.contains("http://") || lower.contains("https://")
        })
}

pub(super) fn extract_fetched_var_assignment(stage: &str) -> Option<String> {
    let trimmed = stage.trim();
    let (name, rhs) = trimmed.split_once('=')?;
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return None;
    }
    let rhs = rhs.trim();
    let inner = rhs
        .strip_prefix("\"$(")
        .and_then(|s| s.strip_suffix(")\""))
        .or_else(|| rhs.strip_prefix("$(").and_then(|s| s.strip_suffix(')')))
        .or_else(|| rhs.strip_prefix("\"`").and_then(|s| s.strip_suffix("`\"")))
        .or_else(|| rhs.strip_prefix('`').and_then(|s| s.strip_suffix('`')))?;
    let Ok(inner_cmds) = super::shell::split_lenient(inner, false) else {
        return None;
    };
    let is_fetch = inner_cmds
        .first()
        .and_then(|w| super::hardline::peel_wrappers(w))
        .is_some_and(|(p, _)| fetch_exec::is_fetch_command(&win::normalize_exe(p)));
    is_fetch.then(|| format!("${name}"))
}

/// Files that a shell, interpreter, or `source` runs from its own arguments. Later flags
/// and data paths belong to the script itself.
pub(super) fn executed_files<'a>(exe: &str, args: &[&'a str]) -> Vec<&'a str> {
    if fetch_exec::is_shell_sink(exe) {
        return shell_files(args);
    }
    let mut it = args.iter().copied().peekable();
    if matches!(exe, "deno" | "bun") {
        it.next_if_eq(&"run");
    }
    let mut stdin_file: Option<&'a str> = None;
    while let Some(word) = it.next() {
        if word == ">" {
            it.next();
            continue;
        }
        if matches!(word, "<" | "0<") {
            if let Some(target) = it.next() {
                stdin_file = Some(target);
            }
            continue;
        }
        if let Some(target) = word
            .strip_prefix("0<")
            .or_else(|| word.strip_prefix('<'))
            .filter(|s| !s.is_empty() && !s.starts_with('<'))
        {
            stdin_file = Some(target);
            continue;
        }
        if matches!(word, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0") {
            continue;
        }
        if word.starts_with('-') && word.len() > 1 {
            match fetch_exec::interpreter_flag(exe, word) {
                fetch_exec::InterpreterFlag::OwnCode => return Vec::new(),
                fetch_exec::InterpreterFlag::TakesNext => {
                    it.next();
                }
                fetch_exec::InterpreterFlag::Plain => {}
            }
            continue;
        }
        return vec![word.trim_start_matches('<')];
    }
    stdin_file.into_iter().collect()
}

fn shell_files<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut files = Vec::new();
    let mut noexec = false;
    let mut options = true;
    let mut it = args.iter().copied();
    while let Some(word) = it.next() {
        if word == ">" || word == "<<<" {
            it.next();
        } else if matches!(word, "<" | "0<") {
            files.extend(it.next());
        } else if word.starts_with("<<") {
            continue;
        } else if let Some(file) = word.strip_prefix('<') {
            files.push(file);
        } else if options && matches!(word, "--" | "-") {
            options = false;
        } else if options && matches!(word, "--rcfile" | "--init-file") {
            files.extend(it.next());
        } else if options && word.starts_with(['-', '+']) {
            if let Some(flags) = word.strip_prefix('-').filter(|f| !f.starts_with('-')) {
                if flags.contains('c') {
                    break;
                }
                noexec |=
                    flags.contains('n') && flags.bytes().all(|b| matches!(b, b'n' | b'v' | b'x'));
            }
            if !word.starts_with("--") && word.ends_with(['o', 'O']) {
                it.next();
            }
        } else {
            files.push(word);
            break;
        }
    }
    if noexec {
        files.clear();
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_download_destinations_and_installer_operands() {
        for exe in ["certutil", "bitsadmin", "start-bitstransfer"] {
            assert!(fetch_exec::is_fetch_command(exe));
            let mut targets = HashSet::new();
            record_downloads(exe, &["sample.txt".into()], &mut targets);
            assert!(targets.contains("sample.txt"));
        }
        for exe in ["mshta", "regsvr32", "msiexec"] {
            assert!(remote_installer(exe, &["https://example.invalid".into()]));
            assert!(!remote_installer(exe, &["local.txt".into()]));
        }
    }

    #[test]
    fn shell_options_do_not_hide_the_script() {
        for args in [
            &["+x", "a.sh"][..],
            &["+o", "posix", "a.sh"],
            &["-eo", "pipefail", "a.sh"],
            &["+O", "extglob", "--", "a.sh"],
            &["--rcfile", "a.sh"],
        ] {
            assert_eq!(shell_files(args), ["a.sh"], "{args:?}");
        }
        assert!(shell_files(&["-n", "a.sh"]).is_empty());
        assert!(shell_files(&["-c", "echo", "a.sh"]).is_empty());
    }
}
