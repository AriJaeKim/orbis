//! Remote fetch-and-execute detection (`curl|sh`, `wget|sh`, `sh <(curl ...)`,
//! `irm|iex`, and same-string download-then-run).
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/fetch_exec.py`, `approval/detection/pipe_launchers.py`,
//! and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

use super::fetch_download::{
    basename_clean, executed_files, extract_fetched_var_assignment, record_downloads,
    record_piped_writes, remote_installer,
};
use super::fetch_subst;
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

pub(super) fn is_shell_sink(base: &str) -> bool {
    SHELL_SINKS.contains(&base)
}

pub(super) fn is_fetch_command(base: &str) -> bool {
    FETCH_COMMANDS.contains(&base)
}

pub(super) fn is_interpreter_sink(base: &str) -> bool {
    INTERPRETER_SINKS.contains(&base)
        || base
            .strip_prefix("python")
            .is_some_and(|rest| rest.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

fn is_ps_iex_sink(base: &str) -> bool {
    matches!(base, "iex" | "invoke-expression")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InterpreterFlag {
    /// The flag supplies the program or only checks it.
    OwnCode,
    TakesNext,
    Plain,
}

/// Classify one interpreter flag, including attached (`-mjson.tool`) and bundled values.
pub(super) fn interpreter_flag(exe: &str, tok: &str) -> InterpreterFlag {
    if matches!(
        tok,
        "--check" | "--version" | "--help" | "--eval" | "--print" | "-V"
    ) || tok.starts_with("--eval=")
    {
        return InterpreterFlag::OwnCode;
    }
    let Some(flags) = tok.strip_prefix('-').filter(|f| !f.starts_with('-')) else {
        return InterpreterFlag::Plain;
    };
    // (program or check flags, flags that consume a value, flags with an attached value)
    let (code, values, attached) = match exe {
        "node" | "deno" | "bun" => ("epc", "r", ""),
        "perl" => ("eEc", "I", "MmiDxCF0"),
        "ruby" => ("ec", "rICE", "KFxTW0"),
        "php" => ("rl", "dc", ""),
        _ => ("cm", "WX", ""),
    };
    for (i, c) in flags.char_indices() {
        if code.contains(c) {
            return InterpreterFlag::OwnCode;
        }
        if values.contains(c) && i + 1 == flags.len() {
            return InterpreterFlag::TakesNext;
        }
        if values.contains(c) || attached.contains(c) {
            break;
        }
    }
    InterpreterFlag::Plain
}

fn interpreter_runs_stdin(exe: &str, args: &[&str]) -> bool {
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
        if matches!(tok, "-" | "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0") {
            return true;
        }
        if tok.starts_with('-') {
            i += match interpreter_flag(exe, tok) {
                InterpreterFlag::OwnCode => return false,
                InterpreterFlag::TakesNext => 2,
                InterpreterFlag::Plain => 1,
            };
            continue;
        }
        // Non-flag script path operand means it is not executing stdin.
        return false;
    }
    true
}

fn shell_runs_piped_stdin(args: &[&str]) -> bool {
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

/// Split a segment on single pipe operators (`|`, `|&`) and output process substitution (`>(`)
/// while emitting group markers `(`, `)` and command-boundary separators `;`, `||`.
pub(super) fn split_pipe_stages(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut stages = Vec::new();
    let mut start = 0;
    let mut group_stack: Vec<bool> = Vec::new();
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
        if b == b'#' && super::ansi_c::is_shell_comment_start(text, i) {
            stages.push(&text[start..i]);
            i += text[i..].find('\n').unwrap_or(bytes.len() - i);
            start = i;
            continue;
        }
        if matches!(b, b'(' | b'{') {
            if text[start..i].trim().is_empty() {
                group_stack.push(true);
                stages.push("(");
                i += 1;
                start = i;
                continue;
            }
            group_stack.push(false);
            i += 1;
            continue;
        }
        if matches!(b, b')' | b'}') {
            if group_stack.pop() == Some(true) {
                if !text[start..i].trim().is_empty() {
                    stages.push(&text[start..i]);
                }
                stages.push(")");
                i += 1;
                start = i;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'>' && bytes.get(i + 1) == Some(&b'|') {
            i += 2;
            continue;
        }
        if b == b'|' {
            if bytes.get(i + 1) == Some(&b'|') {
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
            stages.push(";");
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

pub(super) fn runs_stdin(exe: &str, args: &[&str]) -> bool {
    (matches!(exe, "." | "source")
        && args
            .iter()
            .any(|a| matches!(*a, "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0")))
        || matches!(exe, "at" | "crontab" | "cmd" | "eval")
        || (exe == "deno" && args.starts_with(&["run", "-"]))
        || (is_shell_sink(exe) && shell_runs_piped_stdin(args))
        || is_ps_iex_sink(exe)
        || (is_interpreter_sink(exe) && interpreter_runs_stdin(exe, args))
}

/// Whether a command executes its standard input, directly or from a `-c` body.
pub(super) fn executes_stdin(exe: &str, args: &[String], depth: usize) -> bool {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if runs_stdin(exe, &words) {
        return true;
    }
    let body = match exe {
        "env" => super::hardline::extract_env_split_payload(args),
        _ if is_shell_sink(exe) => super::protected_branches::shell_command(exe, args).ok(),
        _ => None,
    };
    depth < 4
        && body.is_some_and(|body| {
            super::shell::split_lenient(&body, false).is_ok_and(|commands| {
                commands.iter().any(|words| {
                    super::hardline::peel_wrappers(words).is_some_and(|(program, args)| {
                        let exe = super::windows_hardline::normalize_exe(program);
                        exe != "eval" && executes_stdin(&exe, args, depth + 1)
                    })
                })
            })
        })
}

/// Count the compound commands closed and opened by the leading keywords of a command.
pub(super) fn compound_edges(words: &[String]) -> (usize, usize) {
    let (mut closed, mut opened) = (0, 0);
    for word in words {
        match word.as_str() {
            "then" | "else" | "elif" | "do" | "!" | "time" => {}
            "if" | "while" | "until" => opened += 1,
            "for" | "select" | "case" => {
                opened += 1;
                break;
            }
            "fi" | "done" | "esac" => closed += 1,
            _ => break,
        }
    }
    (closed, opened)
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
            r"(?i:\b(?:eval|exec|system|execsync|execfile|popen|passthru|",
            r"shell_exec|subprocess|spawn|child_process|vm\.runin\w+|runin(?:this|new)?context)\b)",
            r"|\bFunction\s*\("
        ))
        .unwrap()
    });
    if !network.is_match(body) {
        return false;
    }
    // `/pattern/.exec(text)` is a JavaScript regex call, not process execution.
    if matches!(exe, "node" | "deno" | "bun") && !body.contains("child_process") {
        static REGEX_EXEC: OnceLock<Regex> = OnceLock::new();
        let calls = REGEX_EXEC.get_or_init(|| Regex::new(r"(\w*)\.exec\s*\(").unwrap());
        let visible = calls.replace_all(body, |call: &regex::Captures<'_>| {
            let receiver = call[1].to_ascii_lowercase();
            if ["cp", "child", "proc", "shell", "bun", "deno"]
                .iter()
                .any(|name| receiver.starts_with(name))
            {
                call[0].to_owned()
            } else {
                "(".to_owned()
            }
        });
        return execution.is_match(&visible);
    }
    execution.is_match(body)
}

fn close_frame(stack: &mut [(bool, bool)], popped: (bool, bool), data_pipe: bool) -> bool {
    let produced = popped.1 || data_pipe;
    if let Some(parent) = stack.last_mut().filter(|_| produced) {
        parent.1 = true;
    }
    produced
}

fn interpreter_evals_piped_stdin(args: &[String]) -> bool {
    args.iter().any(|a| {
        let low = a.to_ascii_lowercase();
        let has_eval = low.contains("eval")
            || low.contains("exec")
            || low.contains("function(")
            || low.contains("new function")
            || low.contains("vm.runin");
        let reads_stdin = low.contains("stdin")
            || low.contains("readfilesync(0")
            || low.contains("open(0")
            || low.contains("/dev/fd/0")
            || low.contains("<>");
        has_eval && reads_stdin
    })
}

fn references_fetched_var(arg: &str, fetched_vars: &HashSet<String>) -> bool {
    if fetched_vars.is_empty() {
        return false;
    }
    if fetched_vars.contains(arg) || fetched_vars.contains(&arg.replace(['{', '}'], "")) {
        return true;
    }
    let normalized = arg.replace(['{', '}'], "");
    fetched_vars.iter().any(|var| {
        normalized.match_indices(var.as_str()).any(|(pos, _)| {
            let after = normalized.as_bytes().get(pos + var.len()).copied();
            !after.is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    })
}

fn interpreter_runs_fetched_var(
    exe: &str,
    args: &[String],
    fetched_vars: &HashSet<String>,
) -> bool {
    if fetched_vars.is_empty() {
        return false;
    }
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if let Some(rest) = arg.strip_prefix("--eval=") {
            return references_fetched_var(rest, fetched_vars);
        }
        if arg.starts_with('-') {
            match interpreter_flag(exe, arg) {
                InterpreterFlag::OwnCode => {
                    return references_fetched_var(arg, fetched_vars)
                        || it
                            .next()
                            .is_some_and(|code| references_fetched_var(code, fetched_vars));
                }
                InterpreterFlag::TakesNext => {
                    it.next();
                }
                InterpreterFlag::Plain => {}
            }
            continue;
        }
        if matches!(arg.as_str(), "<<<" | "0<<<") {
            return it
                .next()
                .is_some_and(|v| references_fetched_var(v, fetched_vars));
        }
        if let Some(rest) = arg.strip_prefix("<<<").or_else(|| arg.strip_prefix("0<<<")) {
            return references_fetched_var(rest, fetched_vars);
        }
        break;
    }
    false
}

/// Track only command-position fetches and only after their stage has
/// been reached. The set persists across statements, pipe state does not.
pub(super) fn has_fetch_chain(text: &str) -> bool {
    let mut targets = HashSet::new();
    let mut fetched_vars = HashSet::new();
    has_fetch_chain_inner(text, &mut targets, &mut fetched_vars, 0)
}

fn has_fetch_chain_inner(
    text: &str,
    targets: &mut HashSet<String>,
    fetched_vars: &mut HashSet<String>,
    depth: usize,
) -> bool {
    if depth > 4 {
        return false;
    }
    // Each stack entry is (inherited_stdin_pipe, group_produced_stdout_pipe).
    let mut pipe_stack: Vec<(bool, bool)> = vec![(false, false)];
    let mut data_pipe = false;
    let mut loop_input = false;
    for stage in split_pipe_stages(text) {
        if stage == "(" {
            pipe_stack.push((data_pipe, false));
            continue;
        }
        if stage == ")" {
            let popped = if pipe_stack.len() > 1 {
                pipe_stack.pop().unwrap()
            } else {
                (false, false)
            };
            data_pipe = close_frame(&mut pipe_stack, popped, data_pipe);
            continue;
        }
        if matches!(stage, "||" | ";") {
            data_pipe = pipe_stack.last().copied().is_some_and(|f| f.0);
            continue;
        }
        let Ok(cmds) = super::shell::split_lenient(stage, false) else {
            continue;
        };
        if cmds.is_empty() {
            continue;
        }
        for (cmd_idx, tokens) in cmds.iter().enumerate() {
            // A compound command shares its standard input with every nested command.
            let (closed, opened) = compound_edges(tokens);
            for _ in 0..closed {
                if pipe_stack.len() > 1 {
                    let popped = pipe_stack.pop().unwrap();
                    data_pipe = close_frame(&mut pipe_stack, popped, data_pipe);
                }
            }
            pipe_stack.extend(std::iter::repeat_n((data_pipe, false), opened));
            let Some((program, args)) = super::hardline::peel_wrappers(tokens) else {
                if let Some(var) = extract_fetched_var_assignment(stage) {
                    fetched_vars.insert(var);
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
                    && (executes_stdin(&exe, args, 0)
                        || (exe == "gcm" && rest.first() == Some(&"iex"))
                        || (is_interpreter_sink(&exe) && interpreter_evals_piped_stdin(args))))
            {
                return true;
            }
            if ((exe == "eval" || is_shell_sink(&exe) || is_ps_iex_sink(&exe))
                && args.iter().any(|a| references_fetched_var(a, fetched_vars)))
                || (is_interpreter_sink(&exe)
                    && interpreter_runs_fetched_var(&exe, args, fetched_vars))
            {
                return true;
            }
            if program == "$"
                && cmds
                    .get(cmd_idx + 1)
                    .and_then(|w| super::hardline::peel_wrappers(w))
                    .is_some_and(|(p, _)| {
                        FETCH_COMMANDS.contains(&super::windows_hardline::normalize_exe(p).as_str())
                    })
            {
                return true;
            }
            if FETCH_COMMANDS.contains(&exe.as_str()) {
                data_pipe = true;
                if let Some(frame) = pipe_stack.last_mut() {
                    frame.1 = true;
                }
                record_downloads(&exe, args, targets);
                continue;
            }
            if data_pipe {
                record_piped_writes(&exe, args, targets);
            }
            if targets.is_empty() && fetched_vars.is_empty() {
                continue;
            }
            let is_downloaded =
                |targets: &HashSet<String>, word: &str| targets.contains(&basename_clean(word));
            if is_ps_iex_sink(&exe)
                && stage
                    .split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '\'' | '"'))
                    .any(|w| is_downloaded(targets, w))
            {
                return true;
            }
            if matches!(exe.as_str(), "mv" | "cp")
                && args.len() > 1
                && args[..args.len() - 1]
                    .iter()
                    .any(|a| is_downloaded(targets, a))
            {
                targets.insert(basename_clean(args.last().unwrap()));
                continue;
            }
            if matches!(exe.as_str(), "start-process" | "saps" | "start")
                && args
                    .iter()
                    .find(|a| !a.starts_with('-'))
                    .is_some_and(|a| is_downloaded(targets, a))
            {
                return true;
            }
            if matches!(exe.as_str(), "pwsh" | "powershell") {
                if let Ok(super::windows_hardline::PsInvocation::File(files)) =
                    super::windows_hardline::ps_invocation(args)
                {
                    if files.first().is_some_and(|a| is_downloaded(targets, a)) {
                        return true;
                    }
                    continue;
                }
            }
            if is_shell_sink(&exe) {
                if let Ok(body) = super::protected_branches::shell_command(&exe, args) {
                    if !body.is_empty()
                        && (body
                            .split_whitespace()
                            .next()
                            .is_some_and(|w| is_downloaded(targets, w))
                            || has_fetch_chain_inner(&body, targets, fetched_vars, depth + 1))
                    {
                        return true;
                    }
                }
            }
            if !program.contains("://")
                && program.contains(['/', '\\'])
                && is_downloaded(targets, program)
            {
                return true;
            }
            if matches!(exe.as_str(), "cat" | "get-content" | "gc") {
                data_pipe |= rest.iter().any(|word| is_downloaded(targets, word));
                if data_pipe {
                    if let Some(frame) = pipe_stack.last_mut() {
                        frame.1 = true;
                    }
                }
            }
            let runs_file = is_shell_sink(&exe)
                || is_interpreter_sink(&exe)
                || matches!(exe.as_str(), "source" | "." | "call");
            if runs_file
                && executed_files(&exe, &rest)
                    .iter()
                    .any(|file| is_downloaded(targets, file))
            {
                return true;
            }
        }
    }
    false
}

/// Detect remote fetch-and-execute chains on a quote-masked (or raw carrier-unwrapped) variant.
pub(super) fn detect_fetch_exec(quote_masked_variant: &str) -> bool {
    has_fetch_chain(quote_masked_variant)
        || fetch_subst::adjacent_re().is_match(quote_masked_variant)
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
