//! Remote fetch-and-execute detection (`curl|sh`, `wget|sh`, `sh <(curl ...)`,
//! `irm|iex`, and same-string download-then-run).
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/fetch_exec.py`, `approval/detection/pipe_launchers.py`,
//! and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

const SHELL_SINKS: &[&str] = &[
    "sh", "bash", "zsh", "ksh", "dash", "ash", "fish", "csh", "tcsh", "pwsh", "powershell",
];

const INTERPRETER_SINKS: &[&str] = &["python", "python2", "python3", "node", "perl", "ruby", "php"];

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
    "busybox", "toybox", "setsid", "ionice",
];

fn exe_base(word: &str) -> String {
    let trimmed = word.trim_matches(|c| matches!(c, '\'' | '"' | '(' | '{' | ';' | ')'));
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let lower = base.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_owned()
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

fn is_env_assign(tok: &str) -> bool {
    tok.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty()
            && (k.as_bytes()[0].is_ascii_alphabetic() || k.as_bytes()[0] == b'_')
            && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

fn launcher_takes_value(launcher: &str, opt: &str) -> bool {
    match launcher {
        "sudo" => matches!(
            opt,
            "-u" | "-g"
                | "-U"
                | "-C"
                | "-D"
                | "-h"
                | "-p"
                | "-R"
                | "-r"
                | "-t"
                | "-T"
                | "--user"
                | "--group"
                | "--other-user"
                | "--close-from"
                | "--chdir"
                | "--host"
                | "--prompt"
                | "--role"
                | "--type"
                | "--command-timeout"
                | "--chroot"
        ),
        "doas" => matches!(opt, "-u" | "-C"),
        "env" => matches!(opt, "-u" | "-C" | "-a" | "--unset" | "--chdir" | "--argv0"),
        "exec" => opt == "-a",
        "nice" => matches!(opt, "-n" | "--adjustment"),
        "time" => matches!(opt, "-f" | "-o" | "--format" | "--output"),
        "timeout" => matches!(opt, "-s" | "-k" | "--signal" | "--kill-after"),
        "stdbuf" => matches!(opt, "-i" | "-o" | "-e" | "--input" | "--output" | "--error"),
        "ionice" => matches!(opt, "-c" | "-n" | "-p" | "-P" | "-u" | "--class" | "--classdata"),
        _ => false,
    }
}

fn is_lookup_only(launcher: &str, opt: &str) -> bool {
    match launcher {
        "command" => opt.starts_with('-') && !opt.starts_with("--") && opt[1..].contains(['v', 'V']),
        "sudo" => opt == "--list" || (opt.starts_with('-') && !opt.starts_with("--") && opt[1..].contains('l')),
        _ => false,
    }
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
        if is_env_assign(tok) {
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
                    if is_lookup_only(&base, arg) {
                        return None;
                    }
                    i += 1;
                    if !arg.contains('=') && launcher_takes_value(&base, arg) {
                        i += 1;
                    }
                } else if base == "env" && is_env_assign(arg) {
                    i += 1;
                } else if base == "timeout" {
                    // Skip duration positional word.
                    i += 1;
                    break;
                } else {
                    break;
                }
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
        if tok.starts_with('>') || tok.starts_with("2>") || tok.starts_with("1>") || tok.starts_with("&>") {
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
            if matches!(tok, "-m" | "-c" | "--check" | "-l") {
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
            i += if bytes.get(i + 1) == Some(&b'&') { 2 } else { 1 };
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

fn stage_has_fetch(stage: &str) -> bool {
    stage
        .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '{' | '}' | ';'))
        .any(|w| {
            let base = exe_base(w);
            FETCH_COMMANDS.contains(&base.as_str())
        })
}

fn has_piped_fetch_exec(text: &str) -> bool {
    let stages = split_pipe_stages(text);
    let mut fetch_active = false;
    for stage in stages {
        if matches!(stage, "||" | ";") {
            fetch_active = false;
            continue;
        }
        if fetch_active {
            let tokens: Vec<&str> = stage.split_whitespace().collect();
            if let Some((sink, rest)) = peel_pipe_sink(&tokens) {
                if (is_shell_sink(&sink) && shell_runs_piped_stdin(rest))
                    || is_ps_iex_sink(&sink)
                    || (is_interpreter_sink(&sink) && interpreter_runs_stdin(rest))
                {
                    return true;
                }
            }
        }
        if stage_has_fetch(stage) {
            fetch_active = true;
        }
    }
    false
}

fn process_and_ps_subst_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"(?is)",
            // sh/bash/zsh/dash/ksh/source/. <(curl|wget ...)
            r"(?:^|[\s;&|(])(?:(?:[\w./\\-]*[/\\])?(?:bash|sh|zsh|ksh|dash|ash)|source|\.)\s+<\s*<?\s*\(\s*(?:curl|wget)\b",
            // eval/source/. "$(curl|wget ...)" or backtick
            r"|(?:^|[\s;&|(])(?:eval|source|\.)\s+",
            r#"["']?(?:\$\(\s*|`\s*)(?:curl|wget)\b"#,
            // PowerShell: iex/Invoke-Expression (irm|iwr|Invoke-WebRequest|Invoke-RestMethod|New-Object ...WebClient)
            r"|\b(?:iex|invoke-expression)\b(?:\s+-command\b)?\s*[\(\s]*(?:(?:iwr|irm|invoke-webrequest|invoke-restmethod)\b|\(\s*new-object\b[^\n;]*webclient)",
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

fn download_targets(text: &str) -> HashMap<String, usize> {
    static FETCH_RE: OnceLock<Regex> = OnceLock::new();
    static OUT_RE: OnceLock<Regex> = OnceLock::new();
    static URL_RE: OnceLock<Regex> = OnceLock::new();
    let fetch_re = FETCH_RE.get_or_init(|| Regex::new(r"(?i)\b(?:curl|wget)\b").unwrap());
    let out_re = OUT_RE.get_or_init(|| {
        Regex::new(r#"(?i)(?:\s-[a-z]*o\s*|\s--output(?:-document)?(?:=|\s+)|>>?\s*)['"]?([^\s;&|<>'"`()]+)"#).unwrap()
    });
    let url_re = URL_RE.get_or_init(|| Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://[^\s;&|<>'"`()]+"#).unwrap());

    let mut targets = HashMap::new();
    let mut pos = 0;
    while let Some(m) = fetch_re.find_at(text, pos) {
        let seg_end = text[m.end()..]
            .find(['\n', ';', '&', '|'])
            .map_or(text.len(), |rel| m.end() + rel);
        let seg = &text[m.end()..seg_end];
        for cap in out_re.captures_iter(seg) {
            if let Some(t) = cap.get(1) {
                let name = basename_clean(t.as_str());
                if !name.is_empty() {
                    targets.entry(name).or_insert(seg_end);
                }
            }
        }
        let is_remote_name = m.as_str().eq_ignore_ascii_case("curl")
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
                    targets.entry(name).or_insert(seg_end);
                }
            }
        }
        pos = seg_end;
    }
    targets
}

fn has_download_then_run(text: &str) -> bool {
    let targets = download_targets(text);
    if targets.is_empty() {
        return false;
    }
    let min_end = *targets.values().min().unwrap_or(&text.len());
    if min_end >= text.len() {
        return false;
    }
    let tail = &text[min_end..];
    // Walk later command segments separated by `;`, `&&`, `||`, `\n`.
    let mut offset = min_end;
    for raw_seg in tail.split([';', '\n']) {
        let seg_start = offset;
        offset += raw_seg.len() + 1;
        for part in raw_seg.split("&&").flat_map(|s| s.split("||")) {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            // PowerShell `Get-Content FILE | iex` or `iex (gc FILE)`.
            if lower.contains("iex") || lower.contains("invoke-expression") {
                for (name, &dl_end) in &targets {
                    if seg_start >= dl_end
                        && trimmed
                            .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '\'' | '"'))
                            .any(|w| basename_clean(w) == *name)
                    {
                        return true;
                    }
                }
            }
            let tokens: Vec<&str> = trimmed.split_whitespace().collect();
            if tokens.is_empty() {
                continue;
            }
            // Skip `command -v`.
            if tokens[0] == "command"
                && tokens
                    .get(1)
                    .is_some_and(|f| f.starts_with('-') && f.contains(['v', 'V']))
            {
                continue;
            }
            let Some((exe, rest)) = peel_pipe_sink(&tokens) else {
                continue;
            };
            // Direct execution (`./script.sh` or `/tmp/script.sh`), never a URL.
            if !tokens[0].contains("://") && (tokens[0].contains('/') || tokens[0].contains('\\')) {
                let base = basename_clean(tokens[0]);
                if targets.get(&base).is_some_and(|&dl_end| seg_start >= dl_end) {
                    return true;
                }
            }
            // Shell, interpreter, `source`, `.`, `call`, or `cat FILE | sh`.
            if is_shell_sink(&exe) || is_interpreter_sink(&exe) || matches!(exe.as_str(), "source" | "." | "call") {
                // Skip syntax-check-only runs (`bash -n`, `node --check`, `php -l`, `ruby -wc`).
                if rest.iter().any(|f| {
                    matches!(*f, "-n" | "--check" | "-l" | "-wc" | "-cw")
                        || (is_shell_sink(&exe)
                            && f.starts_with('-')
                            && !f.starts_with("--")
                            && f[1..].contains('n')
                            && f[1..].bytes().all(|b| matches!(b, b'n' | b'v' | b'x')))
                }) {
                    continue;
                }
                for tok in rest {
                    let clean = tok.trim_start_matches('<');
                    let base = basename_clean(clean);
                    if targets.get(&base).is_some_and(|&dl_end| seg_start >= dl_end) {
                        return true;
                    }
                }
            } else if exe == "cat" && trimmed.contains('|') {
                let stages = split_pipe_stages(trimmed);
                if stages.len() >= 2 {
                    let rhs: Vec<&str> = stages[1].split_whitespace().collect();
                    let sink_runs = peel_pipe_sink(&rhs).is_some_and(|(s, r)| {
                        (is_shell_sink(&s) && shell_runs_piped_stdin(r))
                            || is_ps_iex_sink(&s)
                            || (is_interpreter_sink(&s) && interpreter_runs_stdin(r))
                    });
                    if sink_runs
                        && stages[0]
                            .split_whitespace()
                            .skip(1)
                            .any(|w| targets.contains_key(&basename_clean(w)))
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Detect remote fetch-and-execute chains on a quote-masked (or raw carrier-unwrapped) variant.
pub(super) fn detect_fetch_exec(quote_masked_variant: &str) -> bool {
    has_piped_fetch_exec(quote_masked_variant)
        || process_and_ps_subst_re().is_match(quote_masked_variant)
        || has_download_then_run(quote_masked_variant)
}
