//! Remote fetch-and-execute detection (`curl|sh`, `wget|sh`, `sh <(curl ...)`,
//! `irm|iex`, and same-string download-then-run).
//!
//! Portions derived from NousResearch/hermes-agent
//! (https://github.com/NousResearch/hermes-agent) under the MIT License:
//! `approval/detection/fetch_exec.py`, `approval/detection/pipe_launchers.py`,
//! and `approval/detection/patterns.py`.
#![forbid(unsafe_code)]

use super::fetch_download::{
    basename_clean, executed_files, extract_fetched_var_assignments, record_downloads,
    record_piped_writes, remote_installer,
};
use super::{
    fetch_subst,
    redirects::{self, plain},
};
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
    if redirects::replaces_stdin(args) {
        return false;
    }
    let args = plain(args);
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].trim_end_matches([')', '}', ';']);
        if tok.is_empty() {
            i += 1;
            continue;
        }
        if tok == "-" || redirects::is_stdin_path(tok) {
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

/// Split a segment on single pipe operators (`|`, `|&`) and output process substitution (`>(`)
/// while emitting group markers `(`, `)` and command-boundary separators `;`, `||`.
pub(super) fn split_pipe_stages(text: &str, ps: bool) -> Vec<&str> {
    let escape = if ps { b'`' } else { b'\\' };
    // PowerShell also continues a pipeline when the next line starts with the pipe.
    let continues = |after: usize| {
        let rest = text[after..].trim_start();
        ps && rest.starts_with('|') && !rest.starts_with("||")
    };
    let bytes = text.as_bytes();
    let mut stages = Vec::new();
    let mut start = 0;
    // For each open bracket: whether it is a brace, and whether it is a group.
    let mut open: Vec<(bool, bool)> = Vec::new();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != Some(b'\'') && b == escape && i + 1 < bytes.len() {
            i += 1 + text[i + 1..].chars().next().map_or(0, char::len_utf8);
            continue;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if let Some(end) = super::ansi_c::skip_dollar(text, i, false).filter(|_| !ps) {
            i = end;
            continue;
        }
        if matches!(b, b'\'' | b'"') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'#'
            && if ps {
                super::ps_text::starts_line_comment(text, i)
            } else {
                super::ansi_c::is_shell_comment_start(text, i)
            }
        {
            let ends_command = !text[start..i].trim().is_empty();
            stages.push(&text[start..i]);
            i += text[i..].find('\n').unwrap_or(bytes.len() - i);
            start = i;
            if ends_command && !continues(i) {
                stages.push(";");
            }
            continue;
        }
        if matches!(b, b'(' | b'{') {
            let prefix = &text[start..i];
            let group = b == b'(' || bytes.get(i + 1).is_some_and(u8::is_ascii_whitespace);
            let begins = prefix.trim().is_empty() || (!ps && super::groups::precedes_group(prefix));
            open.push((b == b'{', group && begins));
            if group && begins {
                if !prefix.trim().is_empty() {
                    stages.push(prefix);
                }
                stages.push("(");
                i += 1;
                start = i;
                continue;
            }
            i += 1;
            continue;
        }
        if matches!(b, b')' | b'}') {
            // The braces of `{}` and `${x}` are words. One that is still open at a `)` is one too.
            while b == b')' && open.pop_if(|(brace, _)| *brace).is_some() {}
            let closed = open.pop_if(|(brace, _)| *brace == (b == b'}'));
            if closed.is_some_and(|(_, group)| group) {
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
        if b == b'\n' && !text[start..i].trim().is_empty() && continues(i) {
            i += 1;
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
        if matches!(b, b';' | b'\n')
            || (b == b'&' && !super::heredoc::is_fd_redirect_ampersand(bytes, i))
        {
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
    (matches!(exe, "." | "source") && redirects::sources_stdin(args))
        || matches!(exe, "at" | "crontab" | "cmd" | "eval")
        || (exe == "deno" && args.starts_with(&["run", "-"]))
        || (matches!(exe, "pwsh" | "powershell")
            && super::fetch_download::ps_runs_piped_stdin(args))
        || (is_shell_sink(exe)
            && !matches!(exe, "pwsh" | "powershell")
            && super::fetch_download::shell_runs_piped_stdin(exe, args))
        || is_ps_iex_sink(exe)
        || (is_interpreter_sink(exe) && interpreter_runs_stdin(exe, args))
}

/// Whether a command executes its standard input, directly or from a `-c` body.
pub(super) fn executes_stdin(exe: &str, args: &[String], depth: usize) -> bool {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if runs_stdin(exe, &words) {
        return true;
    }
    if exe == "parallel" {
        // With no template, each input line is a command.
        return super::parallel::input_command(args, "").is_some_and(|body| body.is_empty());
    }
    let body = match exe {
        "env" => super::wrappers::extract_env_split_payload(args),
        "split" | "gsplit" => super::tool_commands::carried(exe, args).pop(),
        _ if is_shell_sink(exe) => super::wrappers::shell_command(exe, args).ok(),
        _ => None,
    };
    body.is_some_and(|body| script_executes_stdin(&body, depth))
}

/// Whether a command in the text that `eval` runs executes standard input.
pub(super) fn eval_executes_stdin(args: &[String], depth: usize) -> bool {
    let args = super::wrappers::eval_args(redirects::plain(args));
    script_executes_stdin(&args.join(" "), depth)
}

fn script_executes_stdin(body: &str, depth: usize) -> bool {
    depth < 4
        && super::shell::split_lenient(body, false).is_ok_and(|commands| {
            commands.iter().any(|words| {
                super::wrappers::peel_wrappers(words).is_some_and(|(program, args)| {
                    match super::windows_hardline::normalize_exe(program).as_str() {
                        "eval" => eval_executes_stdin(args, depth + 1),
                        exe => executes_stdin(exe, args, depth + 1),
                    }
                })
            })
        })
}

/// Count the compound commands closed and opened by the leading keywords of a command.
pub(super) fn compound_edges(words: &[String]) -> (usize, usize) {
    let (mut closed, mut opened) = (0, 0);
    let (mut at, mut after_time) = (0, false);
    while let Some(word) = words.get(at) {
        at += 1;
        // `time -p` and `time --` still time the compound command that follows.
        if after_time && matches!(word.as_str(), "-p" | "--") {
            continue;
        }
        after_time = word == "time";
        match word.as_str() {
            "then" | "else" | "elif" | "do" | "!" | "time" => {}
            "if" | "while" | "until" => opened += 1,
            "for" | "select" | "case" => {
                opened += 1;
                // The command can follow in `for name do`.
                match super::wrappers::keywords(&words[at - 1..]) {
                    0 => break,
                    count => at += count - 1,
                }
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

fn interpreter_evals_piped_stdin(exe: &str, args: &[String]) -> bool {
    // A call, a callback such as `map(eval, ...)`, or a bare Perl or Ruby `eval`. Names that
    // only contain these words, such as `retrieval` or `execution_id`, run nothing.
    static CALL: OnceLock<Regex> = OnceLock::new();
    static BARE: OnceLock<Regex> = OnceLock::new();
    let call = CALL.get_or_init(|| {
        Regex::new(r"\b(?:eval|exec|execscript|runinthiscontext|runinnewcontext)\s*\(|[(,=]\s*(?:eval|exec)\s*[,);]")
            .unwrap()
    });
    let bare =
        BARE.get_or_init(|| Regex::new(r"\b(?:eval|exec|instance_eval|class_eval)\b").unwrap());
    args.iter().any(|a| {
        let low = a.to_ascii_lowercase();
        let has_eval = call.is_match(&low)
            || (matches!(exe, "perl" | "ruby") && bare.is_match(&low))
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
    let mut it = plain(args).iter();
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
        return false;
    }
    redirects::here_string(args).is_some_and(|v| references_fetched_var(v, fetched_vars))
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
    let mut pending_var: Option<(String, i32)> = None;
    for stage in split_pipe_stages(text, false) {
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
            pending_var = None;
            continue;
        }
        let (assigned_vars, opened_var) = extract_fetched_var_assignments(stage);
        fetched_vars.extend(assigned_vars);
        let opened_here = opened_var.is_some();
        if let Some(var) = opened_var {
            pending_var = Some(var);
        }
        let Ok(cmds) = super::shell::split_lenient(stage, false) else {
            continue;
        };
        if cmds.is_empty() {
            continue;
        }
        let cmds: Vec<Vec<String>> = cmds
            .into_iter()
            .map(|w| {
                if w.iter().any(|tok| tok.contains('{')) {
                    super::command_context::expand(&w).unwrap_or(w)
                } else {
                    w
                }
            })
            .collect();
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
            let Some((program, args)) = super::wrappers::peel_wrappers(tokens) else {
                continue;
            };
            let exe = super::windows_hardline::normalize_exe(program);
            let rest: Vec<_> = args.iter().map(String::as_str).collect();
            let operands = plain(args);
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
                        || (is_interpreter_sink(&exe)
                            && interpreter_evals_piped_stdin(&exe, args))))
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
            if matches!(exe.as_str(), "echo" | "printf")
                && args.iter().any(|a| references_fetched_var(a, fetched_vars))
            {
                data_pipe = true;
                if let Some(frame) = pipe_stack.last_mut() {
                    frame.1 = true;
                }
            }
            if program == "$"
                && cmds
                    .get(cmd_idx + 1)
                    .and_then(|w| super::wrappers::peel_wrappers(w))
                    .is_some_and(|(p, _)| {
                        FETCH_COMMANDS.contains(&super::windows_hardline::normalize_exe(p).as_str())
                    })
            {
                return true;
            }
            if FETCH_COMMANDS.contains(&exe.as_str()) {
                data_pipe = true;
                if let Some((var, _)) = &pending_var {
                    fetched_vars.insert(var.clone());
                }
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
                && operands.len() > 1
                && operands[..operands.len() - 1]
                    .iter()
                    .any(|a| is_downloaded(targets, a))
            {
                targets.insert(basename_clean(operands.last().unwrap()));
                continue;
            }
            if matches!(exe.as_str(), "start-process" | "saps" | "start")
                && operands
                    .iter()
                    .find(|a| !a.starts_with('-'))
                    .is_some_and(|a| is_downloaded(targets, a))
            {
                return true;
            }
            if matches!(exe.as_str(), "pwsh" | "powershell") {
                if let Ok(super::windows_hardline::PsInvocation::File(inline, files)) =
                    super::windows_hardline::ps_invocation(operands)
                {
                    if inline
                        .or_else(|| files.first().map(String::as_str))
                        .is_some_and(|a| is_downloaded(targets, a))
                    {
                        return true;
                    }
                    continue;
                }
            }
            if is_shell_sink(&exe) {
                if let Ok(body) = super::wrappers::shell_command(&exe, args) {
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
                data_pipe |= operands
                    .iter()
                    .map(String::as_str)
                    .chain(redirects::stdin_file(args))
                    .any(|word| is_downloaded(targets, word));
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
        if !opened_here {
            if let Some((_, depth_ref)) = &mut pending_var {
                for b in stage.bytes() {
                    if b == b'(' {
                        *depth_ref += 1;
                    } else if b == b')' {
                        *depth_ref -= 1;
                    }
                }
                if *depth_ref <= 0 {
                    pending_var = None;
                }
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
