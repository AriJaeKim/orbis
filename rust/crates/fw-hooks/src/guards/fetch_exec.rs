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
    "python", "python2", "python3", "node", "perl", "ruby", "php",
];

const FETCH_COMMANDS: &[&str] = &[
    "curl",
    "wget",
    "irm",
    "iwr",
    "invoke-webrequest",
    "invoke-restmethod",
];

const LAUNCHER_WORDS: &[&str] = &[
    "sudo", "doas", "env", "exec", "command", "nohup", "nice", "time", "timeout", "stdbuf",
    "busybox", "toybox", "setsid", "ionice", "xargs", "flock", "prlimit", "wsl",
];

fn exe_base(word: &str) -> String {
    let trimmed = word.trim_matches(|c| matches!(c, '\'' | '"' | '(' | '{' | ';' | ')'));
    super::windows_hardline::normalize_exe(trimmed)
}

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

/// Strip leading subshell/group tokens, env assignments, and wrapper launchers on a pipe RHS.
/// Returns `(sink_exe, remaining_args)` or `None` if it is a lookup-only invocation.
fn peel_pipe_sink<'a>(tokens: &'a [&'a str]) -> Option<(String, &'a [&'a str])> {
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].trim_start_matches(['(', '{']);
        if tok.is_empty() {
            i += 1;
            continue;
        }
        if super::hardline::is_env_assignment(tok) {
            i += 1;
            continue;
        }
        let base = exe_base(tok);
        if LAUNCHER_WORDS.contains(&base.as_str()) {
            i += 1;
            if matches!(base.as_str(), "busybox" | "toybox") {
                if tokens.get(i).is_some_and(|t| t.starts_with('-')) {
                    return None;
                }
                continue;
            }
            while let Some(&arg) = tokens.get(i) {
                if arg == "--" {
                    i += 1;
                    break;
                }
                if arg.starts_with('-') && arg != "-" {
                    if super::protected_branches::is_lookup_only(&base, arg) {
                        return None;
                    }
                    i += 1;
                    if super::protected_branches::wrapper_options(&base)
                        .1
                        .contains(&arg)
                    {
                        i += 1;
                    }
                } else if base == "env" && super::hardline::is_env_assignment(arg) {
                    i += 1;
                } else {
                    break;
                }
            }
            if matches!(base.as_str(), "timeout" | "flock") {
                i += 1; // duration or lock file, including after --
            }
            continue;
        }
        return Some((base, &tokens[i + 1..]));
    }
    None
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
        if tok == "-" {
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
fn split_pipe_stages(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut stages = Vec::new();
    let mut start = 0;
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
        if matches!(b, b';' | b'\n') || (b == b'&' && bytes.get(i + 1) == Some(&b'&')) {
            stages.push(&text[start..i]);
            stages.push(";");
            i += if b == b'&' { 2 } else { 1 };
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
    (is_shell_sink(exe) && shell_runs_piped_stdin(args))
        || is_ps_iex_sink(exe)
        || (is_interpreter_sink(exe) && interpreter_runs_stdin(args))
}

/// Inspect code arguments only at an interpreter invocation. A URL alone
/// or a network import without an execution operation is insufficient.
pub(super) fn inline_fetch_exec(exe: &str, args: &[String]) -> bool {
    if !is_interpreter_sink(exe) {
        return false;
    }
    let Some((i, _)) = args
        .iter()
        .enumerate()
        .take_while(|(_, a)| a.starts_with('-'))
        .find(|(_, a)| matches!(a.as_str(), "-c" | "-e" | "-E" | "-r" | "--eval"))
    else {
        return false;
    };
    let Some(body) = args.get(i + 1) else {
        return false;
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
            r"shell_exec|runinthiscontext|function)\b"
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
            r#"(?:^|[\s;&|(])(?:(?:[\w./\\-]*[/\\])?(?:bash|sh|zsh|ksh|dash|ash)|source|\.)\s+(?:-[\w-]+\s+)*(?:<\s*\(|(?:<<<\s*)?["']?(?:\$\(|`))\s*(?:curl|wget)\b"#,
            // eval/source/. "$(curl|wget ...)" or backtick
            r"|(?:^|[\s;&|(])(?:eval|source|\.)\s+",
            r#"["']?(?:\$\(\s*|`\s*)(?:curl|wget)\b"#,
            // PowerShell: iex/Invoke-Expression (irm|iwr|Invoke-WebRequest|Invoke-RestMethod|New-Object ...WebClient)
            r"|\b(?:iex|invoke-expression)\b(?:\s+-(?:c|command)\b)?\s*[$\(\s]*(?:(?:iwr|irm|invoke-webrequest|invoke-restmethod)\b|(?:new-object\s+|\[)(?:system\.)?net\.webclient\b)",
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

fn record_downloads(exe: &str, seg: &str, targets: &mut HashSet<String>) {
    static OUT_RE: OnceLock<Regex> = OnceLock::new();
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    let out_re = OUT_RE.get_or_init(|| {
        Regex::new(r#"(?i)(?:\s-outfile(?:\s+|:)|\s-[a-z]*o\s*|\s--output(?:-document)?(?:=|\s+)|>(?:>|\|)?\s*)['"]?([^\s;&|<>'"`()]+)"#).unwrap()
    });
    let url_re =
        URL_RE.get_or_init(|| Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://[^\s;&|<>'"`()]+"#).unwrap());

    for cap in out_re.captures_iter(seg) {
        if let Some(t) = cap.get(1) {
            let name = basename_clean(t.as_str());
            if !name.is_empty() {
                targets.insert(name);
            }
        }
    }
    let is_remote_name = exe == "curl"
        && seg.split_whitespace().any(|w| {
            w == "--remote-name"
                || w == "--remote-name-all"
                || (w.starts_with('-') && !w.starts_with("--") && w[1..].contains('O'))
        });
    if is_remote_name {
        for um in url_re.find_iter(seg) {
            let path_part = um.as_str().split(['?', '#']).next().unwrap_or("");
            let name = basename_clean(path_part);
            if !name.is_empty() {
                targets.insert(name);
            }
        }
    }
}

/// Track only command-position fetches and only after their stage has
/// been reached. The set persists across statements, pipe state does not.
fn has_fetch_chain(text: &str) -> bool {
    let mut targets = HashSet::new();
    let mut data_pipe = false;
    for stage in split_pipe_stages(text) {
        if matches!(stage, "||" | ";") {
            data_pipe = false;
            continue;
        }
        let tokens: Vec<_> = stage.split_whitespace().collect();
        let Some((exe, rest)) = peel_pipe_sink(&tokens) else {
            continue;
        };
        if data_pipe && runs_stdin(&exe, rest) {
            return true;
        }
        if FETCH_COMMANDS.contains(&exe.as_str()) {
            data_pipe = true;
            record_downloads(&exe, stage, &mut targets);
            continue;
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
        let program = tokens[tokens.len() - rest.len() - 1];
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
