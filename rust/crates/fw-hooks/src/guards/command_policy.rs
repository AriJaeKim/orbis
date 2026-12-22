//! Read-only classification of sensitive paths and command chains.
#![forbid(unsafe_code)]
use super::{
    fetch_exec, hardline,
    shell::{self, Finding},
    windows_hardline::{self as win, normalize_exe},
};
use std::rc::Rc;

#[derive(Default)]
pub(super) struct Policy {
    credential: bool,
    network: bool,
}

fn credential_path(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let p = path.trim_end_matches('/');
    p.ends_with("/.ssh")
        || p.contains(".ssh/id_") && !p.ends_with(".pub")
        || [
            ".aws/credentials",
            ".claude/.credentials.json",
            ".codex/auth.json",
        ]
        .iter()
        .any(|suffix| p.ends_with(suffix))
}
fn startup(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let name = path.rsplit('/').next().unwrap_or("");
    matches!(
        name,
        "agents.md"
            | "claude.md"
            | ".bashrc"
            | ".bash_profile"
            | ".profile"
            | ".zshrc"
            | "$profile"
            | "authorized_keys"
    ) || path.contains(".git/hooks/")
}
fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0, 0);
    let (mut star_p, mut star_t) = (None, 0);
    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == b'?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == b'*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == b'*' {
        pi += 1;
    }
    pi == pattern.len()
}

pub(super) fn process_name(a: &str) -> bool {
    let low = a.to_ascii_lowercase();
    let targets = [
        "fw-daemon",
        "fw-daemon.exe",
        "fw-hook-shim",
        "fw-hook-shim.exe",
    ];
    if low.contains(['*', '?']) {
        let literal_len = low.bytes().filter(|b| !matches!(b, b'*' | b'?')).count();
        literal_len >= 3
            && targets
                .iter()
                .any(|name| glob_match(low.as_bytes(), name.as_bytes()))
    } else {
        low.len() >= 3 && targets.iter().any(|name| name.starts_with(&low))
    }
}

/// `pkill` matches its operand as a pattern anywhere in the process name.
pub(super) fn process_pattern(a: &str) -> bool {
    if process_name(a) {
        return true;
    }
    let low = a.to_ascii_lowercase();
    if a.starts_with('-') || low.len() < 2 {
        return false;
    }
    let names = ["fw-daemon", "fw-hook-shim"];
    names.iter().any(|name| name.contains(&low))
        || regex::RegexBuilder::new(&low)
            .size_limit(1 << 16)
            .build()
            .is_ok_and(|pattern| names.iter().any(|name| pattern.is_match(name)))
}

const PS_BINARY_OPS: &[&str] = &[
    "eq",
    "ne",
    "gt",
    "ge",
    "lt",
    "le",
    "like",
    "notlike",
    "match",
    "notmatch",
    "replace",
    "contains",
    "notcontains",
    "in",
    "notin",
    "and",
    "or",
    "xor",
    "band",
    "bor",
    "bxor",
    "shl",
    "shr",
    "split",
    "join",
    "is",
    "isnot",
    "as",
    "f",
];

fn is_ps_binary_op(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix('-') else {
        return false;
    };
    let low = rest.to_ascii_lowercase();
    PS_BINARY_OPS.contains(&low.as_str())
        || low
            .strip_prefix(['c', 'i'])
            .is_some_and(|op| PS_BINARY_OPS.contains(&op))
}

fn has_credential_arg(exe: &str, args: &[String]) -> bool {
    let is_ssh = matches!(exe, "ssh" | "scp");
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if is_ssh {
            if a == "-i" {
                i += 2;
                continue;
            }
            if a.starts_with("-i") && a.len() > 2 {
                i += 1;
                continue;
            }
        }
        if credential_path(a) {
            return true;
        }
        i += 1;
    }
    false
}

fn rm_has_unknown_var_target(args: &[String]) -> bool {
    let mut has_rec = false;
    let mut end_opts = false;
    let mut operands = Vec::new();
    for a in args {
        if !end_opts && a == "--" {
            end_opts = true;
            continue;
        }
        if !end_opts && a.starts_with('-') && a.len() > 1 {
            let low = a.to_ascii_lowercase();
            let posix_rec = !low.starts_with("--")
                && low[1..].contains('r')
                && low[1..]
                    .bytes()
                    .all(|b| matches!(b, b'r' | b'f' | b'i' | b'd' | b'v' | b'p' | b'w' | b'x'));
            if (low.starts_with("--r") && "--recursive".starts_with(&low))
                || posix_rec
                || win::is_ps_recurse_flag(&low)
            {
                has_rec = true;
            }
        } else {
            operands.push(a.as_str());
        }
    }
    has_rec
        && operands.iter().any(|op| {
            let low = op.trim_matches(['\'', '"']).replace('\\', "/").to_ascii_lowercase();
            let has_home_child = (low.starts_with("$home/")
                || low.starts_with("${home}/")
                || low.starts_with("$userprofile/")
                || low.starts_with("${userprofile}/"))
                && !low.contains("..");
            let tail = super::normalized_tail(&low, false);
            let first = tail.split('/').next().unwrap_or("");
            // `/$X`, `/./$X`, `//$X`, `/tmp/../$X` can collapse to `/` when `X` is empty.
            let root_child = low.starts_with('/') && first.contains('$');
            root_child || (low.starts_with('$') && !has_home_child)
        })
}

fn ps_remove_has_unknown_var_target(args: &[String]) -> bool {
    let has_rec = args.iter().any(|a| win::is_ps_recurse_flag(a));
    if !has_rec || args.iter().any(|a| a.eq_ignore_ascii_case("-whatif")) {
        return false;
    }
    win::ps_target_operands(args).iter().any(|op| {
        let low = op.trim_matches(['\'', '"']).replace('\\', "/").to_ascii_lowercase();
        if low.is_empty() {
            return false;
        }
        let has_home_child = (low.starts_with("$home/")
            || low.starts_with("${home}/")
            || low.starts_with("$env:userprofile/")
            || low.starts_with("$userprofile/"))
            && !low.contains("..");
        (low.contains('$') || (low.starts_with('%') && low[1..].contains('%'))) && !has_home_child
    })
}

pub(super) fn is_glob_program(program: &str, ps: bool) -> bool {
    if program.contains(['*', '?']) {
        return true;
    }
    program.contains('[')
        && !matches!(program, "[" | "[[")
        && !program.contains("]::")
        && !(ps && program.starts_with('[') && program.contains(']'))
}

fn xargs_runs_recursive_rm(args: &[String]) -> bool {
    let tail = super::protected_branches::wrapper_args("xargs", args)
        .unwrap_or_else(|_| super::protected_branches::fallback_wrapper_tail("xargs", args));
    let Some((prog, rest)) = tail.split_first() else {
        return false;
    };
    if normalize_exe(prog) != "rm" {
        return false;
    }
    for arg in rest {
        if arg == "--" {
            break;
        }
        let low = arg.to_ascii_lowercase();
        if (low.starts_with("--r") && "--recursive".starts_with(&low))
            || (low.starts_with('-') && !low.starts_with("--") && low[1..].contains('r'))
            || win::is_ps_recurse_flag(&low)
        {
            return true;
        }
    }
    false
}

impl Policy {
    pub(super) fn inspect(
        &mut self,
        program: &str,
        exe: &str,
        args: &[String],
        ps: bool,
    ) -> Option<Finding> {
        let has = |word: &str| args.iter().any(|a| a == word);
        self.network |= matches!(
            exe,
            "curl"
                | "wget"
                | "ssh"
                | "scp"
                | "nc"
                | "iwr"
                | "irm"
                | "invoke-webrequest"
                | "invoke-restmethod"
        );
        self.credential |=
            has_credential_arg(exe, args) && !matches!(exe, "echo" | "printf" | "write-output");
        if self.credential && self.network {
            return Some(Finding::SensitiveTransfer);
        }
        if self.credential {
            return Some(Finding::SensitiveRead);
        }
        if (exe == "schtasks" && has("/create"))
            || (exe == "reg"
                && has("add")
                && args
                    .iter()
                    .any(|a| a.ends_with("\\run") || a.ends_with("\\runonce")))
            || args.windows(2).any(|w| w[0] == ">" && startup(&w[1]))
            || (matches!(
                exe,
                "cp" | "mv"
                    | "copy"
                    | "copy-item"
                    | "install"
                    | "add-content"
                    | "set-content"
                    | "out-file"
                    | "tee"
                    | "touch"
                    | "rm"
            ) && args.iter().any(|a| startup(a)))
        {
            return Some(Finding::Startup);
        }
        if matches!(exe, "pwsh" | "powershell") && win::ps_invocation(args).is_err()
            || matches!(exe, "remove-item" | "ri")
                && (args.iter().any(|a| a.starts_with('@'))
                    || ps_remove_has_unknown_var_target(args))
            || is_glob_program(program, ps)
            || (exe.contains('$')
                && !exe.contains('=')
                && (!ps || !args.first().is_some_and(|a| is_ps_binary_op(a))))
            || (exe == "rm" && rm_has_unknown_var_target(args))
            || (exe == "xargs" && xargs_runs_recursive_rm(args))
        {
            return Some(Finding::Windows);
        }
        None
    }
}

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

fn extract_cat_herestring(args: &[String]) -> Option<String> {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let stripped = arg.strip_prefix("0<<<").map_or(arg.as_str(), |_| &arg[1..]);
        if stripped == "<<<" {
            return it.next().cloned();
        }
        if let Some(rest) = stripped.strip_prefix("<<<") {
            return Some(rest.to_owned());
        }
    }
    None
}

/// The literal text that `echo`, `printf`, or a `cat` here-string writes.
fn literal_output(exe: &str, args: &[String]) -> Option<String> {
    match exe {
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
        "cat" => extract_cat_herestring(args),
        _ => None,
    }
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

fn xargs_replace_str(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        if arg == "--" || !arg.starts_with('-') {
            break;
        }
        if arg == "-I" {
            return args.get(i + 1).map(String::as_str);
        }
        if let Some(val) = arg
            .strip_prefix("-I")
            .or_else(|| arg.strip_prefix("--replace="))
            .filter(|v| !v.is_empty())
        {
            return Some(val);
        }
        if matches!(arg.as_str(), "-i" | "--replace") {
            return Some("{}");
        }
        if matches!(
            arg.as_str(),
            "-n" | "-P" | "-d" | "-L" | "-E" | "-s" | "--max-args" | "--max-procs" | "--delimiter"
        ) {
            i += 2;
            continue;
        }
        i += 1;
    }
    None
}

fn expand_xargs_command(xargs_args: &[String], body: &str) -> Option<String> {
    let tail = super::protected_branches::wrapper_args("xargs", xargs_args)
        .unwrap_or_else(|_| super::protected_branches::fallback_wrapper_tail("xargs", xargs_args));
    let (prog, rest) = tail.split_first()?;
    if fetch_exec::is_shell_sink(&normalize_exe(prog)) {
        return Some(body.to_owned());
    }
    let val = body.trim();
    if val.is_empty() {
        return None;
    }
    if let Some(repl) = xargs_replace_str(xargs_args) {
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

// Only re-inspect literal producer arguments when a command consumes stdin.
// Do not decode unknown pipelines or execute input to resolve them.
pub(super) fn stdin_commands(text: &str, ps: bool) -> (Vec<String>, Option<Finding>) {
    let mut bodies: Vec<Rc<str>> = Vec::new();
    let finding = scan_pipelines(text, ps, &mut bodies);
    if finding.is_some_and(Finding::is_deny) {
        return (bodies.iter().map(|b| b.to_string()).collect(), finding);
    }
    if ps || text.contains(['`', '^']) {
        let win = super::command_context::windows_variant(text);
        if win != text {
            let mut win_bodies = Vec::new();
            if let Some(win_finding) = scan_pipelines(&win, true, &mut win_bodies) {
                if win_finding.is_deny() {
                    return (
                        bodies.iter().map(|b| b.to_string()).collect(),
                        Some(win_finding),
                    );
                }
            }
        }
    }
    (bodies.iter().map(|b| b.to_string()).collect(), finding)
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
    // Open parentheses since a shell took `<(...)` as its script.
    let mut process_sink = None::<i64>;
    for stage in fetch_exec::split_pipe_stages(text) {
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
            let words = if raw_words.iter().any(|w| w.contains('{')) {
                match super::command_context::expand(&raw_words) {
                    Ok(v) => v,
                    Err(_) => return Some(Finding::ParserBudgetExceeded),
                }
            } else {
                raw_words
            };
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
            let Some((p, args)) = hardline::peel_wrappers(&words) else {
                continue;
            };
            let exe = normalize_exe(p);
            let sourced = matches!(exe.as_str(), "source" | ".");
            if fetch_exec::is_shell_sink(&exe) || matches!(exe.as_str(), "cmd" | "env") || sourced {
                let script = args.iter().position(|a| a.ends_with('<'));
                if let Some(at) = script.filter(|_| stage.contains("<(")) {
                    if fetch_exec::executes_stdin(&exe, &args[..at], 0) || (sourced && at == 0) {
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
                    if let Some(cmd) = expand_xargs_command(&words[at + 1..], &body) {
                        run(cmd.into());
                    }
                }
            }
            if let Some(produced) = literal_output(&exe, args) {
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
                || (exe == "cat" && args.iter().any(|a| !a.starts_with('-')))
            {
                objects.opaque = true;
                data = None;
            }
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
            let sink_whatif = win::whatif_preview_is_real(text, ps)
                && args.iter().any(|a| a.eq_ignore_ascii_case("-whatif"));
            if ((objects.recursive
                && matches!(
                    exe.as_str(),
                    "remove-item" | "ri" | "rm" | "del" | "rd" | "rmdir" | "erase"
                )
                && args.iter().any(|a| win::is_ps_force_flag(a)))
                || (objects.shadow && exe == "remove-ciminstance"))
                && !sink_whatif
            {
                return Some(Finding::Hardline(
                    hardline::HardlineKind::WindowsDestructive,
                ));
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
