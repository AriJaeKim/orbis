//! Remote fetch-and-execute detection (`curl|sh`, `wget|sh`, `sh <(curl ...)`,
//! `irm|iex`, and same-string download-then-run).
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/fetch_exec.py`, `approval/detection/pipe_launchers.py`,
//! and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

const SHELL_SINKS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "ksh",
    "dash",
    "ash",
    "fish",
    "csh",
    "tcsh",
    "pwsh",
    "powershell",
];

const INTERPRETER_SINKS: &[&str] = &[
    "py", "pypy", "deno", "bun", "python", "python2", "python3", "node", "perl", "ruby", "php",
];

const FETCH_COMMANDS: &[&str] = &[
    "aria2c",
    "certutil",
    "start-bitstransfer",
    "bitsadmin",
    "curl",
    "wget",
    "irm",
    "iwr",
    "invoke-webrequest",
    "invoke-restmethod",
];

fn is_shell_sink(base: &str) -> bool {
    SHELL_SINKS.contains(&base)
}

fn is_interpreter_sink(base: &str) -> bool {
    INTERPRETER_SINKS.contains(&base)
        || base
            .strip_prefix("python")
            .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

fn is_ps_iex_sink(base: &str) -> bool {
    matches!(base, "iex" | "invoke-expression")
}

fn interpreter_runs_stdin(args: &[&str]) -> bool {
    let mut i = 0;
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
        // Input redirect replaces stdin.
        if tok.starts_with('<') || tok.starts_with("0<") {
            return false;
        }
        if matches!(tok, "-W" | "-X") {
            i += 2;
            continue;
        }
        if matches!(tok, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0") {
            return true;
        }
        if tok.starts_with('-') {
            // `-m module` or `-c code` runs its own argument, not piped stdin.
            if matches!(
                tok,
                "-m" | "-c" | "--check" | "-l" | "--version" | "-V" | "--help"
            ) {
                return false;
            }
            i += 1;
            continue;
        }
        // Non-flag script path operand means it is not executing stdin.
        return false;
    }
    true
}

fn shell_runs_piped_stdin(args: &[&str]) -> bool {
    // Reject `bash -n` (syntax check only).
    let non_empty: Vec<&str> = args
        .iter()
        .map(|s| s.trim_end_matches([')', '}', ';']))
        .filter(|s| !s.is_empty())
        .collect();
    non_empty.is_empty()
        || !non_empty.iter().all(|f| {
            f.starts_with('-')
                && !f.starts_with("--")
                && f[1..].contains('n')
                && f[1..].bytes().all(|b| matches!(b, b'n' | b'v' | b'x'))
        })
}

/// Split a segment on single pipe operators (`|`, `|&`) and output process substitution (`>(`)
/// while skipping logical OR (`||`) and quoted strings.
pub(super) fn split_pipe_stages(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut stages = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != Some(b'\'') && b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if matches!(b, b'\'' | b'"') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if matches!(b, b'(' | b'{') {
            depth += 1;
        }
        if matches!(b, b')' | b'}') {
            depth = depth.saturating_sub(1);
        }
        if b == b'#' && super::ansi_c::is_shell_comment_start(text, i) {
            stages.push(&text[start..i]);
            i += text[i..].find('\n').unwrap_or(bytes.len() - i);
            start = i;
            continue;
        }
        if b == b'>' && bytes.get(i + 1) == Some(&b'|') {
            i += 2;
            continue;
        }
        if b == b'|' {
            if bytes.get(i + 1) == Some(&b'|') {
                // `||` is logical OR, not a pipe: start a fresh command group.
                stages.push(&text[start..i]);
                stages.push("||");
                i += 2;
                start = i;
                continue;
            }
            stages.push(&text[start..i]);
            i += if bytes.get(i + 1) == Some(&b'&') {
                2
            } else {
                1
            };
            start = i;
            continue;
        }
        if b == b'>' && bytes.get(i + 1) == Some(&b'(') {
            stages.push(&text[start..i]);
            i += 2;
            start = i;
            continue;
        }
        if b == b'\n' && text[start..i].trim().is_empty() {
            i += 1;
            start = i;
            continue;
        }
        if b == b'&' && bytes.get(i + 1) == Some(&b'(') && text[start..i].trim().is_empty() {
            i += 1;
            start = i;
            continue;
        }
        if matches!(b, b';' | b'\n') || (b == b'&' && (i == 0 || bytes[i - 1] != b'>')) {
            stages.push(&text[start..i]);
            if depth == 0 {
                stages.push(";");
            }
            i += if b == b'&' && bytes.get(i + 1) == Some(&b'&') {
                2
            } else {
                1
            };
            start = i;
            continue;
        }
        i += 1;
    }
    if start < text.len() {
        stages.push(&text[start..]);
    }
    stages
}

fn runs_stdin(exe: &str, args: &[&str]) -> bool {
    (matches!(exe, "." | "source")
        && args
            .iter()
            .any(|a| matches!(*a, "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0")))
        || matches!(exe, "at" | "crontab" | "cmd" | "eval")
        || (exe == "deno" && args.starts_with(&["run", "-"]))
        || (is_shell_sink(exe) && shell_runs_piped_stdin(args))
        || is_ps_iex_sink(exe)
        || (is_interpreter_sink(exe) && interpreter_runs_stdin(args))
}

/// Inspect code arguments only at an interpreter invocation. A URL alone
/// or a network import without an execution operation is insufficient.
pub(super) fn inline_fetch_exec(exe: &str, args: &[String]) -> bool {
    if !is_interpreter_sink(exe) {
        return false;
    }
    let mut it = args.iter();
    let body = loop {
        let Some(arg) = it.next() else { return false };
        if matches!(arg.as_str(), "-W" | "-X") {
            it.next();
            continue;
        }
        if let Some(code) = arg.strip_prefix("--eval=") {
            break code;
        }
        if arg == "--eval" {
            break it.next().map_or("", String::as_str);
        }
        let Some(flags) = arg.strip_prefix('-') else {
            return false;
        };
        if flags.starts_with('-') {
            continue;
        }
        let code_flags = match exe {
            "node" | "deno" | "bun" | "perl" | "ruby" => "eE",
            "php" => "r",
            _ => "c",
        };
        if let Some(i) = flags.find(|c| code_flags.contains(c)) {
            let attached = &flags[i + 1..];
            break if attached.is_empty() {
                it.next().map_or("", String::as_str)
            } else {
                attached
            };
        }
    };
    static NETWORK: OnceLock<Regex> = OnceLock::new();
    static EXEC: OnceLock<Regex> = OnceLock::new();
    let network = NETWORK.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)https?://|\b(?:curl|wget|fetch|urlopen|requests\.get|https?\.get|",
            r"file_get_contents|open_uri|uri\.open|lwp::simple)\b"
        ))
        .unwrap()
    });
    let execution = EXEC.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)\b(?:eval|exec|system|execsync|execfile|popen|passthru|",
            r"shell_exec|subprocess|run|spawn|runinthiscontext|function)\b"
        ))
        .unwrap()
    });
    network.is_match(body) && execution.is_match(body)
}

fn process_and_ps_subst_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?is)",
            // sh/bash/zsh/dash/ksh/source/. <(curl|wget ...)
            r#"(?:^|[\s;&|(])(?:(?:[\w./\\-]*[/\\])?(?:bash|sh|zsh|ksh|dash|ash|python[0-9.]*|node|py|bun)|source|\.)\s+"#,
            r#"(?:-[\w-]+\s+)*(?:<\s*\(|(?:<<<\s*)?["']?(?:\$\(|`))\s*(?:(?:command|sudo)\s+)*(?:[\w./-]*/)?(?:curl|wget)\b"#,
            // eval/source/. "$(curl|wget ...)" or backtick
            r"|(?:^|[\s;&|(])(?:eval|source|\.)\s+",
            r#"["']?(?:\$\(\s*|`\s*)(?:curl|wget)\b"#,
            // PowerShell: iex/Invoke-Expression (irm|iwr|Invoke-WebRequest|Invoke-RestMethod|New-Object ...WebClient)
            r"|\b(?:iex|invoke-expression)\b(?:\s+-(?:c|command)\b)?\s*[$\(\s]*(?:(?:curl|wget|iwr|irm|invoke-webrequest|invoke-restmethod)\b|(?:new-object\s+|\[)(?:system\.)?net\.webclient\b)",
            r"|\bwebclient\b[^;\n|]*\.downloadstring\s*\([^;\n|]*\|\s*(?:iex|invoke-expression)\b",
            // PowerShell: [scriptblock]::Create((irm|iwr ...))
            r"|\[scriptblock\]::create\s*\([\s(]*(?:iwr|irm|invoke-webrequest|invoke-restmethod)\b"
        ))
        .unwrap()
    })
}

fn basename_clean(path: &str) -> String {
    let p = path
        .trim_matches(|c| matches!(c, '\'' | '"' | ')' | '`' | ';'))
        .replace('\\', "/");
    p.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn record_downloads(exe: &str, args: &[String], targets: &mut HashSet<String>) {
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
            continue;
        }
        let path = if matches!(
            lower.as_str(),
            "-outfile" | "--output-document" | "--output" | ">"
        ) || a == "-O"
            || (exe != "wget" && a == "-o")
        {
            it.next().map(String::as_str)
        } else if matches!(exe, "certutil" | "bitsadmin" | "start-bitstransfer")
            && !a.starts_with('-')
            && !a.contains("://")
        {
            Some(a.as_str())
        } else if let Some((key, value)) = lower.split_once(['=', ':']) {
            matches!(key, "-outfile" | "--output" | "--output-document").then_some(value)
        } else if a.starts_with('-') && !a.starts_with("--") {
            let flag = if exe == "wget" { 'O' } else { 'o' };
            a.split_once(flag).map(|(_, v)| v).filter(|v| !v.is_empty())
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

fn remote_installer(exe: &str, args: &[String]) -> bool {
    matches!(exe, "mshta" | "regsvr32" | "msiexec")
        && args.iter().any(|a| {
            let lower = a.to_ascii_lowercase();
            lower.contains("http://") || lower.contains("https://")
        })
}

/// Track only command-position fetches and only after their stage has
/// been reached. The set persists across statements, pipe state does not.
pub(super) fn has_fetch_chain(text: &str) -> bool {
    let mut targets = HashSet::new();
    let mut data_pipe = false;
    let mut fetched_vars = HashSet::new();
    let mut loop_input = false;
    for stage in split_pipe_stages(text) {
        if matches!(stage, "||" | ";") {
            data_pipe = false;
            continue;
        }
        let Ok(cmds) = super::shell::split_lenient(stage, false) else {
            continue;
        };
        let Some(tokens) = cmds.first() else { continue };
        let Some((program, args)) = super::hardline::peel_wrappers(tokens) else {
            if let Some((name, _)) = stage.trim().split_once("=$(") {
                if cmds
                    .get(1)
                    .and_then(|w| super::hardline::peel_wrappers(w))
                    .is_some_and(|(p, _)| {
                        FETCH_COMMANDS.contains(&super::windows_hardline::normalize_exe(p).as_str())
                    })
                {
                    fetched_vars.insert(format!("${name}"));
                }
            }
            continue;
        };
        let exe = super::windows_hardline::normalize_exe(program);
        let rest: Vec<_> = args.iter().map(String::as_str).collect();
        if remote_installer(&exe, args) {
            return true;
        }
        if data_pipe && exe == "read" {
            loop_input = true;
        }
        if (loop_input && exe == "eval")
            || (data_pipe
                && (runs_stdin(&exe, &rest)
                    || (exe == "gcm" && rest.first() == Some(&"iex"))
                    || (is_interpreter_sink(&exe)
                        && args
                            .iter()
                            .any(|a| a.contains("stdin") && a.contains("exec")))))
        {
            return true;
        }
        if (exe == "eval" || is_shell_sink(&exe)) && args.iter().any(|a| fetched_vars.contains(a)) {
            return true;
        }
        if program == "$"
            && cmds
                .get(1)
                .and_then(|w| super::hardline::peel_wrappers(w))
                .is_some_and(|(p, _)| {
                    FETCH_COMMANDS.contains(&super::windows_hardline::normalize_exe(p).as_str())
                })
        {
            return true;
        }
        if FETCH_COMMANDS.contains(&exe.as_str()) {
            data_pipe = true;
            record_downloads(&exe, args, &mut targets);
            continue;
        }
        if data_pipe && exe == "tee" {
            targets.extend(
                args.iter()
                    .take_while(|a| *a != ">")
                    .filter(|a| !a.starts_with('-'))
                    .map(|a| basename_clean(a)),
            );
        }
        if targets.is_empty() {
            continue;
        }
        let downloaded = |word: &str| targets.contains(&basename_clean(word));
        if is_ps_iex_sink(&exe)
            && stage
                .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '\'' | '"'))
                .any(downloaded)
        {
            return true;
        }
        if matches!(exe.as_str(), "mv" | "cp")
            && args.len() > 1
            && args[..args.len() - 1].iter().any(|a| downloaded(a))
        {
            targets.insert(basename_clean(args.last().unwrap()));
            continue;
        }
        if matches!(exe.as_str(), "start-process" | "saps")
            && args
                .iter()
                .find(|a| !a.starts_with('-'))
                .is_some_and(|a| downloaded(a))
        {
            return true;
        }
        if matches!(exe.as_str(), "pwsh" | "powershell") {
            if let Ok(super::windows_hardline::PsInvocation::File(files)) =
                super::windows_hardline::ps_invocation(args)
            {
                if files.first().is_some_and(|a| downloaded(a)) {
                    return true;
                }
                continue;
            }
        }
        if is_shell_sink(&exe) {
            if let Ok(body) = super::protected_branches::shell_command(&exe, args) {
                if body.split_whitespace().next().is_some_and(downloaded) {
                    return true;
                }
            }
        }
        if !program.contains("://") && program.contains(['/', '\\']) && downloaded(program) {
            return true;
        }
        if matches!(exe.as_str(), "cat" | "get-content" | "gc") {
            data_pipe |= rest.iter().any(|word| downloaded(word));
        }
        if is_shell_sink(&exe)
            || is_interpreter_sink(&exe)
            || matches!(exe.as_str(), "source" | "." | "call")
        {
            // Only the script operand is executable. Later flags and data paths
            // belong to the script itself.
            let mut it = rest.iter().copied();
            while let Some(word) = it.next() {
                if matches!(word, "--check" | "-wc" | "-cw" | "-m" | "-c" | "-e")
                    || (exe == "php" && word == "-l")
                    || (is_shell_sink(&exe)
                        && word.starts_with('-')
                        && !word.starts_with("--")
                        && word[1..].contains('n')
                        && word[1..].bytes().all(|b| matches!(b, b'n' | b'v' | b'x')))
                {
                    break;
                }
                if matches!(word, "-o" | "-O" | "-W" | "-X") {
                    it.next();
                } else if !word.starts_with('-') && word != "<" {
                    if downloaded(word.trim_start_matches('<')) {
                        return true;
                    }
                    break;
                }
            }
        }
    }
    false
}

/// Detect remote fetch-and-execute chains on a quote-masked (or raw carrier-unwrapped) variant.
pub(super) fn detect_fetch_exec(quote_masked_variant: &str) -> bool {
    has_fetch_chain(quote_masked_variant)
        || process_and_ps_subst_re().is_match(quote_masked_variant)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_download_destinations_and_installer_operands() {
        for exe in ["certutil", "bitsadmin", "start-bitstransfer"] {
            assert!(FETCH_COMMANDS.contains(&exe));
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
    fn many_downloads_and_expression_words_are_indexed_in_order() {
        let mut text = String::from("iex (gc last.ps1);");
        for n in 0..800 {
            text.push_str(&format!("curl -o data{n} url;"));
        }
        text.push_str("iex (");
        text.push_str(&"other ".repeat(800));
        text.push_str("); iwr url -OutFile last.ps1");
        assert!(!has_fetch_chain(&text));
        text.push_str("; iex (gc last.ps1)");
        assert!(has_fetch_chain(&text));
    }
}
