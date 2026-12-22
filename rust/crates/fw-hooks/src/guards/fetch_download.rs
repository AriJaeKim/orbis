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

fn is_valid_var_name(name: &str) -> bool {
    !name.is_empty()
        && (name.as_bytes()[0].is_ascii_alphabetic() || name.as_bytes()[0] == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Strip leading `export`/`local`/`declare`/`readonly`/`typeset` and their flags.
fn strip_decl_prefix(mut rest: &str) -> &str {
    rest = rest.trim_start();
    let mut words = rest.split_whitespace();
    if let Some(first) = words.next() {
        if matches!(
            first,
            "export" | "local" | "declare" | "readonly" | "typeset"
        ) {
            rest = rest[first.len()..].trim_start();
            while let Some(tok) = rest.split_whitespace().next() {
                if tok == "--" {
                    rest = rest[2..].trim_start();
                    break;
                }
                if tok.starts_with(['-', '+']) && tok.len() > 1 {
                    rest = rest[tok.len()..].trim_start();
                } else {
                    break;
                }
            }
        }
    }
    rest
}

/// Extract variable names (`$a`) assigned from a command substitution that fetches remote
/// content (supporting bare assignments, `export`/`local`/`declare`/`readonly`, and piped
/// command substitutions). Also returns any unclosed `name=$(...` assignment whose body
/// continues into subsequent pipe stages.
pub(super) fn extract_fetched_var_assignments(stage: &str) -> (Vec<String>, Option<(String, i32)>) {
    let mut vars = Vec::new();
    let mut open_var = None;
    let mut rest = strip_decl_prefix(stage);
    while !rest.is_empty() {
        let Some(eq) = rest.find('=') else {
            break;
        };
        let raw_name = rest[..eq].trim_end_matches('+');
        if !is_valid_var_name(raw_name) {
            // Advance past a non-assignment token if present (e.g. `export foo bar=$(curl ...)`).
            let Some(ws) = rest.find(char::is_whitespace) else {
                break;
            };
            rest = rest[ws..].trim_start();
            continue;
        }
        let after_eq = &rest[eq + 1..];
        let bytes = after_eq.as_bytes();
        let (mut i, mut quote) = (0usize, None::<u8>);
        let mut fetched = false;
        let mut unclosed_depth = 0i32;
        while i < bytes.len() {
            let b = bytes[i];
            if quote != Some(b'\'') && b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if quote == Some(b'\'') {
                if b == b'\'' {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if b == b'\'' && quote.is_none() {
                quote = Some(b'\'');
                i += 1;
                continue;
            }
            if b == b'"' {
                quote = if quote == Some(b'"') {
                    None
                } else {
                    Some(b'"')
                };
                i += 1;
                continue;
            }
            if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
                let end = super::fetch_subst::body_end(after_eq, i + 2);
                let body = &after_eq[i + 2..end];
                if super::fetch_subst::fetches(body, 0) {
                    fetched = true;
                }
                if end >= bytes.len() {
                    unclosed_depth += 1;
                    i = bytes.len();
                    break;
                }
                i = end + 1;
                continue;
            }
            if b == b'`' {
                let mut end = i + 1;
                while end < bytes.len() && bytes[end] != b'`' {
                    end += if bytes[end] == b'\\' && end + 1 < bytes.len() {
                        2
                    } else {
                        1
                    };
                }
                let body = &after_eq[i + 1..end.min(bytes.len())];
                if super::fetch_subst::fetches(body, 0) {
                    fetched = true;
                }
                i = (end + 1).min(bytes.len());
                continue;
            }
            if quote.is_none() && b.is_ascii_whitespace() {
                break;
            }
            i += 1;
        }
        if fetched {
            vars.push(format!("${raw_name}"));
        }
        if unclosed_depth > 0 {
            open_var = Some((format!("${raw_name}"), unclosed_depth));
        }
        rest = after_eq[i..].trim_start();
    }
    (vars, open_var)
}

pub(super) fn shell_runs_piped_stdin(args: &[&str]) -> bool {
    let mut i = 0;
    let mut saw_s = false;
    let mut saw_noexec = false;
    while i < args.len() {
        let tok = args[i].trim_end_matches([')', '}', ';']);
        if tok.is_empty() {
            i += 1;
            continue;
        }
        // Output redirects leave stdin intact.
        if tok.starts_with('>')
            || tok.starts_with("2>")
            || tok.starts_with("1>")
            || tok.starts_with("&>")
        {
            i += if matches!(tok, ">" | ">>" | "2>" | "1>" | "&>" | "&>>") {
                2
            } else {
                1
            };
            continue;
        }
        if tok.starts_with('<') || tok.starts_with("0<") {
            return false;
        }
        if matches!(tok, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0") {
            return !saw_noexec;
        }
        if tok == "--" {
            if saw_s {
                return !saw_noexec;
            }
            let next = args
                .get(i + 1)
                .map(|s| s.trim_end_matches([')', '}', ';']))
                .unwrap_or("");
            return !saw_noexec
                && (next.is_empty()
                    || matches!(next, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0"));
        }
        if matches!(tok, "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file") {
            i += 2;
            continue;
        }
        if tok.starts_with('-') || tok.starts_with('+') {
            if matches!(tok, "--version" | "--help" | "-V") {
                return false;
            }
            if tok.starts_with('-') && !tok.starts_with("--") {
                let flags = &tok[1..];
                if flags.contains('c') {
                    return false;
                }
                if flags.contains('n') && flags.bytes().all(|b| matches!(b, b'n' | b'v' | b'x')) {
                    saw_noexec = true;
                }
                if flags.contains('s') {
                    saw_s = true;
                }
            }
            if !tok.starts_with("--") && tok.ends_with(['o', 'O']) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        // Non-flag operand: script filename unless `-s` was specified.
        return saw_s && !saw_noexec;
    }
    !saw_noexec
}

/// Whether a `pwsh` / `powershell` invocation executes piped stdin (`pwsh`, `pwsh -NonInteractive`,
/// `pwsh -c -`, `pwsh -Command -`, `pwsh -c:-`, `pwsh -File -`).
pub(super) fn ps_runs_piped_stdin(args: &[&str]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].trim_end_matches([')', '}', ';']);
        if tok.is_empty() {
            i += 1;
            continue;
        }
        if tok.starts_with('>')
            || tok.starts_with("2>")
            || tok.starts_with("1>")
            || tok.starts_with("&>")
        {
            i += if matches!(tok, ">" | ">>" | "2>" | "1>" | "&>" | "&>>") {
                2
            } else {
                1
            };
            continue;
        }
        if tok.starts_with('<') || tok.starts_with("0<") {
            return false;
        }
        if matches!(tok, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0") {
            return true;
        }
        if matches!(
            tok.to_ascii_lowercase().as_str(),
            "-v" | "--version" | "-h" | "-?" | "--help"
        ) {
            return false;
        }
        let Some((kind, inline)) = win::ps_host_option(tok) else {
            return false;
        };
        match kind {
            win::PsOption::Command | win::PsOption::File => {
                let first = inline.filter(|s| !s.is_empty()).or_else(|| {
                    args.get(i + 1)
                        .map(|s| s.trim_end_matches([')', '}', ';']))
                });
                return first.is_some_and(|v| {
                    matches!(v, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0")
                });
            }
            win::PsOption::Encoded | win::PsOption::Unknown => return false,
            win::PsOption::Switch => i += 1,
            win::PsOption::Value => i += if inline.is_some() { 1 } else { 2 },
        }
    }
    true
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
