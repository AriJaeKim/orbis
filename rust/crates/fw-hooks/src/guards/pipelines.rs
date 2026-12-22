//! Literal data and PowerShell objects that a pipeline passes to a command that runs or
//! deletes them. Producers are read, never executed.
#![forbid(unsafe_code)]

use super::{
    command_policy::process_name,
    fetch_exec, hardline, ps_text,
    redirects::{self, plain},
    shell::{self, Finding},
    windows_hardline::{self as win, normalize_exe},
};
use std::rc::Rc;

fn decode_printf_escapes(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 >= bytes.len() {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        i += 1;
        match bytes[i] {
            b'n' => {
                out.push('\n');
                i += 1;
            }
            b'r' => {
                out.push('\r');
                i += 1;
            }
            b't' => {
                out.push('\t');
                i += 1;
            }
            b'\\' => {
                out.push('\\');
                i += 1;
            }
            b'\'' => {
                out.push('\'');
                i += 1;
            }
            b'"' => {
                out.push('"');
                i += 1;
            }
            b'x' => {
                i += 1;
                let start = i;
                while i < bytes.len() && i - start < 2 && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                if i > start {
                    if let Ok(code) = u32::from_str_radix(&s[start..i], 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                            continue;
                        }
                    }
                }
                out.push_str("\\x");
                out.push_str(&s[start..i]);
            }
            b'0'..=b'7' => {
                let start = i;
                while i < bytes.len() && i - start < 3 && (b'0'..=b'7').contains(&bytes[i]) {
                    i += 1;
                }
                let code = u32::from_str_radix(&s[start..i], 8).unwrap_or(0) & 0xff;
                if let Some(ch) = char::from_u32(code) {
                    out.push(ch);
                }
            }
            _ => {
                let ch = s[i..].chars().next().unwrap();
                out.push('\\');
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// The literal text that a producer or a `cat` here-string writes.
fn literal_output(exe: &str, all_args: &[String], ps: bool) -> Option<String> {
    let args = plain(all_args);
    match exe {
        "write-output" | "echo" | "write" if ps || exe == "write-output" => Some(
            args.iter()
                .filter(|a| {
                    let flag = a.to_ascii_lowercase();
                    flag.len() < 2
                        || !["-inputobject", "-noenumerate"]
                            .iter()
                            .any(|name| name.starts_with(&flag))
                })
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(" "),
        ),
        "echo" => {
            let mut decode = false;
            let mut idx = 0;
            while idx < args.len()
                && args[idx].starts_with('-')
                && args[idx].len() > 1
                && args[idx][1..]
                    .bytes()
                    .all(|b| matches!(b, b'n' | b'e' | b'E'))
            {
                if args[idx].contains('e') {
                    decode = true;
                } else if args[idx].contains('E') {
                    decode = false;
                }
                idx += 1;
            }
            let joined = args[idx..].join(" ");
            Some(if decode {
                decode_printf_escapes(&joined)
            } else {
                joined
            })
        }
        "printf" => {
            let args = match args.split_first() {
                Some((first, rest)) if first == "--" => rest,
                _ => args,
            };
            let format_only = args.first().is_some_and(|s| s.starts_with('%'));
            Some(decode_printf_escapes(
                &args[usize::from(format_only)..].join(" "),
            ))
        }
        "cat" => redirects::here_string(all_args).map(str::to_owned),
        _ => None,
    }
}

/// The literal text that one command of a pipeline stage writes.
fn stage_output(stage: &str, words: &[String], ps: bool) -> Option<String> {
    let (program, args) = super::wrappers::peel_wrappers(words)?;
    if ps && plain(args).is_empty() && stage.trim_start().starts_with(['\'', '"', '@']) {
        return Some(program.to_owned());
    }
    literal_output(&normalize_exe(program), args, ps)
}

/// Literal data flowing through one group or compound command.
#[derive(Default)]
struct PipeFrame {
    input: Option<Rc<str>>,
    output: Vec<Rc<str>>,
}

impl PipeFrame {
    /// End one pipeline of the group. Data that only passed through is kept once.
    fn finish(&mut self, data: Option<Rc<str>>) {
        if let Some(data) = data {
            if !self
                .output
                .last()
                .is_some_and(|last| Rc::ptr_eq(last, &data))
            {
                self.output.push(data);
            }
        }
    }
}

fn close_group(frames: &mut Vec<PipeFrame>, data: Option<Rc<str>>) -> Option<Rc<str>> {
    if frames.len() < 2 {
        return data;
    }
    let mut frame = frames.pop()?;
    frame.finish(data);
    match frame.output.len() {
        0 => None,
        1 => frame.output.pop(),
        _ => Some(frame.output.join("\n").into()),
    }
}

#[derive(Clone, Copy, Default)]
struct ObjectPipe {
    recursive: bool,
    /// The objects include a protected root or everything directly under one.
    protected: bool,
    shadow: bool,
    daemon: bool,
    decoder: bool,
    opaque: bool,
}

fn is_pipe_decoder(exe: &str) -> bool {
    matches!(
        exe,
        "base64"
            | "base32"
            | "openssl"
            | "xxd"
            | "od"
            | "rev"
            | "tr"
            | "gunzip"
            | "gzip"
            | "zcat"
            | "gzcat"
            | "bzcat"
            | "xzcat"
            | "bzip2"
            | "xz"
            | "lz4"
            | "zstd"
            | "uudecode"
            | "iconv"
    )
}

fn expand_xargs_command(xargs_args: &[String], body: &str) -> Option<String> {
    let tail = super::wrappers::wrapper_tail("xargs", xargs_args);
    let (prog, rest) = tail.split_first()?;
    if fetch_exec::is_shell_sink(&normalize_exe(prog)) {
        return Some(body.to_owned());
    }
    let val = body.trim();
    if val.is_empty() {
        return None;
    }
    let values = super::wrapper_options::wrapper_options("xargs").1;
    if let Some(repl) = super::parallel::replace_str(xargs_args, values) {
        let replaced: Vec<String> = tail.iter().map(|w| w.replace(repl, val)).collect();
        Some(replaced.join(" "))
    } else {
        let mut out = Vec::with_capacity(rest.len() + 2);
        out.push(prog.clone());
        out.extend(rest.iter().cloned());
        out.push(val.to_owned());
        Some(out.join(" "))
    }
}

/// Whether a command writes a protected root, or its children, to the object pipeline.
fn produces_protected_root(exe: &str, program: &str, args: &[String], at_root: bool) -> bool {
    let roots = |word: &str| win::ps_array_items(word).any(win::protected_root);
    match exe {
        "get-childitem" | "gci" | "ls" | "dir" | "get-item" | "gi" | "resolve-path" | "rvpa"
        | "convert-path" | "cvpa" | "write-output" | "write" | "echo" => {
            let operands = win::ps_target_operands(args);
            let lists = matches!(exe, "get-childitem" | "gci" | "ls" | "dir");
            !win::has_narrowing_ps_include(args)
                && (operands.iter().any(|a| roots(a))
                    || (at_root
                        && lists
                        && operands
                            .iter()
                            .all(|a| matches!(*a, "." | "*" | "./*" | ".\\*"))))
        }
        // A bare string literal is written as is.
        _ => roots(program),
    }
}

// Only re-inspect literal producer arguments when a command consumes stdin.
// Do not decode unknown pipelines or execute input to resolve them.
pub(super) fn stdin_commands(text: &str, ps: bool) -> (Vec<String>, Option<Finding>) {
    let mut bodies: Vec<Rc<str>> = Vec::new();
    let text = if ps {
        ps_text::strip_block_comments(text)
    } else {
        text.into()
    };
    let mut finding = scan_pipelines(&text, ps, &mut bodies);
    if !finding.is_some_and(Finding::is_deny) && (ps || text.contains(['`', '^'])) {
        let win = super::command_context::windows_variant(&text);
        if win != text {
            let win_finding = scan_pipelines(&win, true, &mut bodies);
            if win_finding.is_some_and(Finding::is_deny) {
                finding = win_finding;
            }
            finding = finding.or(win_finding);
        }
    }
    let mut out: Vec<String> = Vec::with_capacity(bodies.len());
    for body in bodies {
        if !out.iter().any(|seen| **seen == *body) {
            out.push(body.to_string());
        }
    }
    (out, finding)
}

fn scan_pipelines(text: &str, ps: bool, bodies: &mut Vec<Rc<str>>) -> Option<Finding> {
    let mut review = None;
    if !text.contains('|') && !text.contains("<(") {
        return None;
    }
    let mut run = |body: Rc<str>| {
        if !bodies.last().is_some_and(|last| Rc::ptr_eq(last, &body)) {
            bodies.push(body);
        }
    };
    let mut frames = vec![PipeFrame::default()];
    // Literal bytes on the pipe into the next stage.
    let mut data: Option<Rc<str>> = None;
    let mut objects = ObjectPipe::default();
    let mut group_depth = 0usize;
    let mut dirs = super::directories::Tracker::default();
    let whatif_real = super::whatif::whatif_preview_is_real(text, ps);
    // Open parentheses since a shell took `<(...)` as its script.
    let mut process_sink = None::<i64>;
    // Two command stages with no separator between them are joined by a pipe.
    let mut joined = false;
    for stage in fetch_exec::split_pipe_stages(text, ps) {
        let piped = joined;
        joined = match stage {
            ";" | "||" => false,
            "(" => joined,
            _ => true,
        };
        if stage == "(" {
            group_depth += 1;
            frames.push(PipeFrame {
                input: data.clone(),
                ..PipeFrame::default()
            });
            continue;
        }
        if stage == ")" {
            group_depth = group_depth.saturating_sub(1);
            data = close_group(&mut frames, data);
            continue;
        }
        if matches!(stage, ";" | "||") {
            if let Some(frame) = frames.last_mut() {
                frame.finish(data.take());
                data.clone_from(&frame.input);
            }
            if group_depth == 0 {
                objects = ObjectPipe::default();
            }
            continue;
        }
        let Ok(commands) = shell::split_lenient(stage, ps) else {
            continue;
        };
        for raw_words in commands {
            let mut exhausted = false;
            // A quoted script keeps its braces for the shell that reads it.
            let written = raw_words
                .iter()
                .any(|w| w.contains('{'))
                .then(|| raw_words.clone());
            let mut readings = super::command_context::readings(raw_words, &mut exhausted);
            let words = readings.pop().unwrap_or_default();
            if exhausted {
                // Later statements can still decide the command.
                review = Some(Finding::ParserBudgetExceeded);
            }
            let (closed, opened) = fetch_exec::compound_edges(&words);
            for _ in 0..closed {
                data = close_group(&mut frames, data);
            }
            for _ in 0..opened {
                frames.push(PipeFrame {
                    input: data.clone(),
                    ..PipeFrame::default()
                });
            }
            let Some((p, args)) = super::wrappers::peel_wrappers(&words) else {
                continue;
            };
            // The end of a compound command passes on what its commands wrote.
            if matches!(p, "fi" | "done" | "esac") {
                objects.opaque |= data.is_none();
                continue;
            }
            let exe = normalize_exe(p);
            let sourced = matches!(exe.as_str(), "source" | ".");
            if fetch_exec::is_shell_sink(&exe)
                || matches!(
                    exe.as_str(),
                    "cmd" | "env" | "iex" | "invoke-expression" | "parallel"
                )
                || sourced
            {
                if let Some(at) = args.iter().position(|a| a.ends_with(redirects::PROCESS)) {
                    if fetch_exec::executes_stdin(&exe, plain(&args[..at]), 0)
                        || (sourced && at == 0)
                    {
                        process_sink = Some(0);
                    }
                }
                if fetch_exec::executes_stdin(&exe, args, 0) {
                    if objects.decoder || (objects.opaque && data.is_none()) {
                        review = Some(Finding::Escape);
                    } else if let Some(body) = data.take() {
                        run(body);
                    }
                    data = None;
                }
            }
            // `xargs` turns piped literal input into command arguments or shell code.
            if let Some(at) = words.iter().position(|w| normalize_exe(w) == "xargs") {
                if let Some(body) = data.take() {
                    if let Some(cmd) = expand_xargs_command(plain(&words[at + 1..]), &body) {
                        run(cmd.into());
                    }
                }
            }
            if exe == "parallel" {
                if let Some(cmd) = data
                    .take()
                    .and_then(|body| super::parallel::input_command(args, &body))
                {
                    run(cmd.into());
                }
            }
            let operands = plain(args);
            // The shell may expand the braces, or pass on the ones that were quoted.
            let expanded = readings.first().unwrap_or(&words);
            let mut produced = stage_output(stage, expanded, ps);
            if let Some(written) = written {
                let literal = stage_output(stage, &written, ps).filter(|t| !t.is_empty());
                produced = match (literal, produced) {
                    (Some(a), Some(b)) if a != b => Some(format!("{a}\n{b}")),
                    (a, b) => a.or(b),
                };
            }
            if let Some(produced) = produced {
                let produced: Rc<str> = produced.into();
                if process_sink.is_some() {
                    run(produced);
                } else {
                    data = Some(produced);
                }
            } else if process_sink.is_some() {
                review = Some(Finding::Escape);
            } else if is_pipe_decoder(&exe) {
                objects.decoder = true;
                data = None;
            } else if !matches!(exe.as_str(), "tee" | "cat")
                || (exe == "cat"
                    && (redirects::replaces_stdin(args)
                        || operands.iter().any(|a| !a.starts_with('-'))))
            {
                objects.opaque = true;
                data = None;
            }
            dirs.follow(&exe, operands);
            let at_root = dirs.dir().is_some_and(win::protected_root);
            objects.protected |= produces_protected_root(&exe, p, operands, at_root);
            objects.recursive |= matches!(exe.as_str(), "get-childitem" | "gci" | "ls" | "dir")
                && args.iter().any(|a| win::is_ps_recurse_flag(a));
            objects.shadow |= exe == "get-ciminstance"
                && args
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case("win32_shadowcopy"));
            objects.daemon |=
                exe == "get-process" && args.iter().any(|a| process_name(&a.to_ascii_lowercase()));
            if objects.daemon && exe == "stop-process" {
                return Some(Finding::SelfRepo);
            }
            let previewed = whatif_real && args.iter().any(|a| a.eq_ignore_ascii_case("-whatif"));
            if previewed {
                continue;
            }
            let deletes = matches!(
                exe.as_str(),
                "remove-item" | "ri" | "rm" | "del" | "rd" | "rmdir" | "erase"
            );
            let recursive =
                objects.recursive || operands.iter().any(|a| win::is_ps_recurse_flag(a));
            if (deletes && recursive && objects.protected)
                || (objects.shadow && exe == "remove-ciminstance")
            {
                return Some(Finding::Hardline(
                    hardline::HardlineKind::WindowsDestructive,
                ));
            }
            if deletes && recursive && piped && operands.iter().any(|a| win::is_ps_force_flag(a)) {
                review.get_or_insert(Finding::Windows);
            }
        }
        if let Some(open) = &mut process_sink {
            *open += stage.bytes().fold(0, |n, b| match b {
                b'(' => n + 1,
                b')' => n - 1,
                _ => n,
            });
            if *open <= 0 {
                process_sink = None;
            }
        }
    }
    review
}
