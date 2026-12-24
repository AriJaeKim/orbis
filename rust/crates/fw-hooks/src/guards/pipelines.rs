//! Literal data and PowerShell objects that a pipeline passes to a command that runs or
//! deletes them. Producers are read, never executed.
#![forbid(unsafe_code)]

use super::{
    ansi_c::expand_ansi_c_quotes,
    brace_expand, command_context,
    command_policy::process_name,
    deobfuscate::ScanBudget,
    directories::{Dir, Tracker},
    fetch_exec, file_removal, groups, hardline,
    inputs::{self, Reader},
    listings::{self, Listing},
    printf, ps_text,
    redirects::{self, plain},
    script_text::{Places, Script},
    shell::{self, Finding},
    variables::{redirects_shell, Variables},
    windows_hardline::{self as win, normalize_exe},
    wrappers::peel_wrappers,
};
use regex::Regex;
use std::{collections::HashSet, rc::Rc, sync::OnceLock};

/// Words with braces that are read as the end of what the shell expands for a producer.
const MAX_BRACED_PREFIX: usize = 32;
/// The size at which no more readings of a producer, or input lines of `xargs`, are added.
const MAX_PIPED_TEXT: usize = 1 << 18;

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
                printf::decode_escapes(&joined, true).0
            } else {
                joined
            })
        }
        "printf" => Some(printf::output(args)),
        "cat" => redirects::here_string(all_args).map(str::to_owned),
        _ => None,
    }
}

/// The literal text that one command of a pipeline stage writes.
fn stage_output(stage: &str, words: &[String], ps: bool) -> Option<String> {
    let (program, args) = peel_wrappers(words)?;
    if ps && plain(args).is_empty() && stage.trim_start().starts_with(['\'', '"', '@']) {
        return Some(program.to_owned());
    }
    literal_output(&normalize_exe(program), args, ps)
}

/// The texts that a stage can write when some of its braces were quoted. The program, its options,
/// and a format can have braces of their own, as in `{echo,} {-n,} '{a,b}'`, so the words up to
/// each of the first ones are expanded, and those before the last one, which can be the script.
/// `exhausted` is set when the stage can write a text that is not in the result.
fn quoted_output(
    stage: &str,
    written: &[String],
    ps: bool,
    exhausted: &mut bool,
) -> Option<String> {
    let braced = written.iter().enumerate().filter(|(_, w)| w.contains('{'));
    let braced: Vec<usize> = braced.map(|(at, _)| at).collect();
    let (first, more) = braced.split_at(braced.len().min(MAX_BRACED_PREFIX));
    let before_last = more.len().checked_sub(2).map(|at| more[at]);
    let mut skipped = more.len() > 1 + usize::from(before_last.is_some());
    let mut texts: Vec<String> = stage_output(stage, written, ps).into_iter().collect();
    let mut size = texts.iter().map(String::len).sum::<usize>();
    for &at in first.iter().chain(&before_last) {
        if size > MAX_PIPED_TEXT {
            skipped = true;
            break;
        }
        let Ok(mut words) = brace_expand::expand(&written[..=at]) else {
            skipped = true;
            break;
        };
        words.extend_from_slice(&written[at + 1..]);
        let text = stage_output(stage, &words, ps).unwrap_or_default();
        if !text.is_empty() && !texts.contains(&text) {
            size += text.len();
            texts.push(text);
        }
    }
    *exhausted |= skipped && !texts.is_empty();
    (!texts.is_empty()).then(|| texts.join("\n"))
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
    listed: Listing,
    shadow: bool,
    daemon: bool,
    decoder: bool,
    opaque: bool,
}

impl ObjectPipe {
    fn add(&mut self, other: ObjectPipe) {
        self.recursive |= other.recursive;
        self.protected |= other.protected;
        self.listed.add(other.listed);
        self.shadow |= other.shadow;
        self.daemon |= other.daemon;
        self.decoder |= other.decoder;
        self.opaque |= other.opaque;
    }

    /// The files for a command that starts here, unless it shares the input around it.
    fn piped(&self, after_pipe: bool) -> Option<Listing> {
        (after_pipe || !self.listed.is_empty()).then_some(self.listed)
    }
}

/// A group or a compound command that is still open.
#[derive(Default)]
struct Group {
    /// The objects that each of its commands reads.
    read: ObjectPipe,
    /// The objects that its commands wrote.
    written: ObjectPipe,
    /// The files on the pipe into it, or `None` when it shares the input of the commands around it.
    piped: Option<Listing>,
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

/// The commands that `xargs` runs for its input. The script of a shell can be the input itself.
fn xargs_commands(xargs_args: &[String], input: &str) -> Vec<String> {
    let tail = super::wrappers::wrapper_tail("xargs", xargs_args);
    let Some((program, _)) = peel_wrappers(tail) else {
        return Vec::new();
    };
    let shell = fetch_exec::is_shell_sink(&normalize_exe(program));
    let mut out: Vec<String> = shell.then(|| input.to_owned()).into_iter().collect();
    let replacement = super::parallel::replacement("xargs", xargs_args);
    if let Some((repl, _)) = replacement {
        out.extend(replaced_words(tail, repl, input));
    }
    if shell {
        out.extend(script_commands(
            tail,
            replacement.map(|(repl, _)| repl),
            input,
        ));
    } else {
        out.extend(replacement.and_then(|(repl, _)| expand_xargs_command(tail, Some(repl), input)));
        if replacement.is_none_or(|(_, may_append)| may_append) {
            out.extend(expand_xargs_command(tail, None, input));
        }
    }
    out
}

/// The script of `xargs sh -c 'rm "$1"' _` for each input word, which is an argument of it.
fn script_commands(tail: &[String], repl: Option<&str>, input: &str) -> Option<String> {
    static POSITIONAL: OnceLock<Regex> = OnceLock::new();
    let positional = POSITIONAL.get_or_init(|| {
        Regex::new(r#""\$\{?[@*]\}?"|\$(?:([0-9@*])|\{([0-9@*])[^}]*\})"#).unwrap()
    });
    let (_, args) = peel_wrappers(tail)?;
    let is_script = |arg: &String| {
        arg.strip_prefix('-')
            .is_some_and(|flags| !flags.starts_with('-') && flags.contains('c'))
    };
    let at = args.iter().position(is_script)?;
    let mut rest = args[at + 1..].iter().skip_while(|arg| arg.starts_with('-'));
    let script = rest.next().filter(|script| script.contains('$'))?;
    let given: Vec<&String> = rest.collect();
    let input = input.replace('\0', "\n");
    let lines = input.lines().map(str::trim);
    let lines = lines.filter(|line| line.contains(char::is_whitespace));
    let mut out = String::new();
    for value in input.split_whitespace().chain(lines) {
        let value = value.trim_matches(['\'', '"']);
        let mut words: Vec<String> = given
            .iter()
            .map(|word| repl.map_or_else(|| (*word).clone(), |repl| word.replace(repl, value)))
            .collect();
        if repl.is_none() {
            words.push(value.to_owned());
        }
        let command = with_loop_values(script, &words, value);
        let command = positional.replace_all(&command, |found: &regex::Captures| {
            let name = found
                .get(1)
                .or(found.get(2))
                .map_or("@", |name| name.as_str());
            match name.parse::<usize>() {
                Ok(at) => words.get(at).map_or(value, String::as_str).to_owned(),
                Err(_) => words[words.len().min(1)..].join(" ") + " " + value,
            }
        });
        out.push_str(&command);
        out.push('\n');
        if out.len() > MAX_PIPED_TEXT {
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// A script, followed by its text for each value of a `for` loop over its arguments.
fn with_loop_values(script: &str, words: &[String], value: &str) -> String {
    static LOOP: OnceLock<Regex> = OnceLock::new();
    let loops = LOOP.get_or_init(|| {
        Regex::new(r#"\bfor\s+([A-Za-z_]\w*)\s*(?:[;\n]|do\b|in\s+"?\$\{?[@*])"#).unwrap()
    });
    let mut out = script.to_owned();
    for found in loops.captures_iter(script) {
        let name = &found[1];
        let Ok(uses) = Regex::new(&format!(r"\$(?:{name}\b|\{{{name}\b[^}}]*\}})")) else {
            continue;
        };
        let given = words.iter().skip(1).map(String::as_str);
        for word in given.chain([value]) {
            out.push('\n');
            out.push_str(&uses.replace_all(script, regex::NoExpand(word)));
            if out.len() > MAX_PIPED_TEXT {
                return out;
            }
        }
    }
    out
}

/// The command of `xargs -I` for each input line, with every word quoted, so that the script in
/// `sh -c 'rm {}'` stays one word. `xargs` removes the quotes that a line has.
fn replaced_words(tail: &[String], repl: &str, input: &str) -> Option<String> {
    let input = input.replace('\0', "\n");
    let command = |value: &str| {
        let words = tail.iter().map(|w| w.replace(repl, value));
        let words: Vec<String> = words
            .map(|w| super::wrappers::quote_word(&w).into_owned())
            .collect();
        words.join(" ") + "\n"
    };
    let mut out = String::new();
    for value in input.lines().map(str::trim).filter(|v| !v.is_empty()) {
        out.push_str(&command(value));
        if value.contains(['\'', '"', '\\']) {
            out.push_str(&command(&value.replace(['\'', '"', '\\'], "")));
        }
        if out.len() > MAX_PIPED_TEXT {
            // The lines that are left are read as the values of one command.
            let all: Vec<&str> = input.lines().collect();
            out.insert_str(0, &command(&all.join(" ")));
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn expand_xargs_command(tail: &[String], repl: Option<&str>, body: &str) -> Option<String> {
    let (prog, rest) = tail.split_first()?;
    // `xargs -0` splits its input at each NUL.
    let body = body.replace('\0', "\n");
    let val = body.trim();
    if val.is_empty() {
        return None;
    }
    if let Some(repl) = repl {
        // Each line is one value. The whole input comes first, in case there are too many.
        let mut out = String::new();
        for value in std::iter::once(val).chain(val.lines().filter(|_| val.contains('\n'))) {
            let replaced: Vec<String> = tail.iter().map(|w| w.replace(repl, value)).collect();
            out.push_str(&replaced.join(" "));
            out.push('\n');
            if out.len() > MAX_PIPED_TEXT {
                break;
            }
        }
        Some(out)
    } else {
        let mut out = Vec::with_capacity(rest.len() + 2);
        out.push(prog.clone());
        out.extend(rest.iter().cloned());
        out.extend(val.lines().map(str::to_owned));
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
// `dir` is the directory that the text starts in.
pub(super) fn stdin_commands(text: &str, ps: bool, dir: &Dir) -> (Vec<String>, Option<Finding>) {
    let mut bodies: Vec<Rc<str>> = Vec::new();
    let text = if ps {
        ps_text::strip_block_comments(text)
    } else {
        text.into()
    };
    let script = Script::new(&text);
    let whole = groups::stages(&text, ps);
    let mut finding = scan_pipelines(&text, whole.clone(), &script, ps, dir, &mut bodies);
    let mut incomplete = false;
    let mut scan = |text: &str, stages: Vec<&str>, script: &Script| {
        if !finding.is_some_and(Finding::is_deny) {
            let found = scan_pipelines(text, stages, script, ps, dir, &mut Vec::new());
            finding = found.filter(|f| f.is_deny()).or(finding);
            incomplete |= script.steps().incomplete();
        }
    };
    if !ps {
        // Text that a here-document gives can look like the end of a quote or of a loop.
        let blanked = script.without_documents();
        let (text, stages) = match &blanked {
            Some(text) => (text.as_ref(), groups::stages(text, ps)),
            None => (&*text, whole),
        };
        if blanked.is_some() {
            scan(text, stages.clone(), &script);
        }
        // The stages do not show a group inside a substitution, or the end of one after a `case`.
        let (stages, skipped) = groups::structured(text, &stages);
        if let Some(stages) = stages {
            // The scans before can have used all steps of the script.
            scan(text, stages, &Script::new(script.text));
        }
        incomplete |= skipped;
    }
    if !finding.is_some_and(Finding::is_deny) && (ps || text.contains(['`', '^'])) {
        let win = command_context::windows_variant(&text);
        if win != text {
            let script = Script::new(&win);
            let stages = groups::stages(&win, true);
            let win_finding = scan_pipelines(&win, stages, &script, true, dir, &mut bodies);
            incomplete |= script.steps().incomplete();
            if win_finding.is_some_and(Finding::is_deny) {
                finding = win_finding;
            }
            finding = finding.or(win_finding);
        }
    }
    if incomplete || script.steps().incomplete() {
        finding.get_or_insert(Finding::ParserBudgetExceeded);
    }
    let mut out: Vec<String> = Vec::with_capacity(bodies.len());
    for body in bodies {
        if !out.iter().any(|seen| **seen == *body) {
            out.push(body.to_string());
        }
    }
    (out, finding)
}

/// `text` has the same offsets as `script`, which has the lines of all here-documents.
fn scan_pipelines(
    text: &str,
    stages: Vec<&str>,
    script: &Script,
    ps: bool,
    dir: &Dir,
    bodies: &mut Vec<Rc<str>>,
) -> Option<Finding> {
    let mut review = None;
    if stages.is_empty() {
        return None;
    }
    let has = |marks: &[&str]| marks.iter().any(|mark| text.contains(mark));
    // Other checks read the commands around a here-document. Only a `read` of it is for this one.
    let only_documents = !has(&["|", "<(", "<<<", "read", "mapfile"]);
    let mut ran = false;
    let mut run = |body: Rc<str>| {
        ran = true;
        if !bodies.last().is_some_and(|last| Rc::ptr_eq(last, &body)) {
            bodies.push(body);
        }
    };
    let mut frames = vec![PipeFrame::default()];
    // Literal bytes on the pipe into the next stage.
    let mut data: Option<Rc<str>> = None;
    let mut objects = ObjectPipe::default();
    let mut groups: Vec<Group> = Vec::new();
    // Returns the files on the pipe into the group.
    let close = |groups: &mut Vec<Group>, objects: &mut ObjectPipe| {
        let group = groups.pop()?;
        objects.add(group.written);
        group.piped
    };
    let mut variables = Variables::default();
    let place = |stage: &str| inputs::offset(text, stage).unwrap_or(text.len());
    let mut dirs = Tracker::new(dir.clone());
    let whatif_real = super::whatif::whatif_preview_is_real(text, ps);
    // Open parentheses since a shell took `<(...)` as its script.
    let mut process_sink = None::<i64>;
    // Two command stages with no separator between them are joined by a pipe.
    let mut joined = false;
    // Whether only keywords such as `do` precede a group.
    let mut keyword = false;
    // Whether a producer can write more than was read.
    let mut partial = false;
    let mut piped = false;
    let mut stages = stages.into_iter().peekable();
    while let Some(stage) = stages.next() {
        let before = std::mem::replace(&mut piped, joined);
        joined = match stage {
            ";" | "||" => false,
            "(" => joined && !keyword,
            // The group reads what the command around it reads.
            groups::INNER => before,
            _ => true,
        };
        if matches!(stage, "(" | groups::INNER) {
            groups.push(Group {
                read: objects,
                written: ObjectPipe::default(),
                piped: objects.piped(joined),
            });
            frames.push(PipeFrame {
                input: data.clone(),
                ..PipeFrame::default()
            });
            continue;
        }
        keyword = !ps && groups::precedes_group(stage);
        if stage == ")" {
            let input = close(&mut groups, &mut objects);
            // The redirections of the group follow it.
            let after = stages.peek().copied().unwrap_or("");
            let own = Reader::new(script, &variables, dirs.dir())
                .redirected(place(after), inputs::shared());
            if let Some(finding) = variables.close(&own, input, groups.len()) {
                return Some(finding);
            }
            data = close_group(&mut frames, data);
            continue;
        }
        if matches!(stage, ";" | "||") {
            if let Some(frame) = frames.last_mut() {
                frame.finish(data.take());
                data.clone_from(&frame.input);
            }
            objects = match groups.last_mut() {
                Some(group) => {
                    group.written.add(objects);
                    group.read
                }
                None => ObjectPipe::default(),
            };
            continue;
        }
        // Only the words count here, so `$'...'` is read as the text that it stands for.
        let decoded = (!ps && stage.contains("$'"))
            .then(|| expand_ansi_c_quotes(stage, &mut ScanBudget::default()).ok())
            .flatten();
        let Ok(commands) = shell::split_lenient(decoded.as_deref().unwrap_or(stage), ps) else {
            continue;
        };
        let at = place(stage);
        let end = at + if at < text.len() { stage.len() } else { 0 };
        let mut places = Places::new(script, at..end);
        // The variable of an array whose values are the next command.
        let mut array = None::<(String, bool)>;
        for raw_words in commands {
            let mut exhausted = false;
            // A quoted script keeps its braces for the shell that reads it.
            let written = raw_words
                .iter()
                .any(|w| w.contains('{'))
                .then(|| raw_words.clone());
            let mut readings = command_context::readings(raw_words, &mut exhausted);
            let words = readings.pop().unwrap_or_default();
            if exhausted {
                // Later statements can still decide the command.
                review = Some(Finding::ParserBudgetExceeded);
            }
            let (closed, opened) = fetch_exec::compound_edges(&words);
            let given = objects.piped(piped);
            let mut input_of_closed = None;
            for _ in 0..closed {
                input_of_closed = close(&mut groups, &mut objects).or(input_of_closed);
                data = close_group(&mut frames, data);
            }
            for _ in 0..opened {
                // Only the first command reads the input here, since a loop often reads it all.
                groups.push(Group {
                    piped: given,
                    ..Group::default()
                });
                frames.push(PipeFrame {
                    input: data.clone(),
                    ..PipeFrame::default()
                });
            }
            if let Some((name, adds)) = array.take() {
                variables.copy(&name, plain(&words), dirs.dir(), adds);
            }
            array = variables.follow(&words, dirs.dir());
            if redirects_shell(&words) {
                let own = Reader::new(script, &variables, dirs.dir()).command(
                    &mut places,
                    &words,
                    redirects_shell,
                );
                variables.redirect_shell(&own, groups.len());
            }
            let Some((p, args)) = peel_wrappers(&words) else {
                continue;
            };
            let exe = normalize_exe(p);
            let ends = matches!(p, "fi" | "done" | "esac");
            let reads = matches!(exe.as_str(), "read" | "mapfile" | "readarray");
            let own = if ends || reads {
                let runs = |words: &[String]| peel_wrappers(words).is_some_and(|(q, _)| q == p);
                Reader::new(script, &variables, dirs.dir()).command(&mut places, &words, runs)
            } else {
                inputs::shared()
            };
            // The end of a compound command passes on what its commands wrote.
            if ends {
                if let Some(finding) = variables.close(&own, input_of_closed, groups.len()) {
                    return Some(finding);
                }
                objects.opaque |= data.is_none();
                continue;
            }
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
                        || (sourced && args[..at].iter().all(|a| a == "--"))
                    {
                        process_sink = Some(0);
                    }
                }
                if fetch_exec::executes_stdin(&exe, args, 0) {
                    if objects.decoder || (objects.opaque && data.is_none()) {
                        review = Some(Finding::Escape);
                    } else if let Some(body) = data.take() {
                        // Shells skip each NUL that they read.
                        run(if body.contains('\0') {
                            body.replace('\0', "").into()
                        } else {
                            body
                        });
                    }
                    data = None;
                }
            }
            let mut input = objects.listed;
            // `xargs` turns piped literal input into command arguments or shell code.
            let xargs = words.iter().position(|w| normalize_exe(w) == "xargs");
            if let Some(text) = data.as_ref().filter(|_| xargs.is_some() || reads) {
                // The names can be meant for a directory that was entered after they were written.
                let named = Listing::text(text, dirs.dir());
                objects.listed.grants |= named.grants;
                input.add(named);
            }
            let listed = objects.listed;
            if (listed.grants || listed.root)
                && file_removal::removes_input(plain(&words), &listed.given(HashSet::new()))
            {
                if let Some(finding) = listed.removed(&words) {
                    return Some(finding);
                }
            }
            if reads {
                variables.read(&exe, args, &own, input, groups.len());
            } else if let Some(finding) = variables.removed(&words, dirs.dir()) {
                return Some(finding);
            }
            if let Some(at) = xargs {
                if let Some(body) = data.take() {
                    for command in xargs_commands(plain(&words[at + 1..]), &body) {
                        run(command.into());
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
                let literal = quoted_output(stage, &written, ps, &mut partial);
                produced = match (literal, produced) {
                    (Some(a), Some(b)) if a != b => Some(format!("{a}\n{b}")),
                    (a, b) => a.or(b),
                };
            }
            dirs.follow(&exe, operands);
            if let Some(produced) = produced {
                objects.listed.grants |= Listing::text(&produced, dirs.dir()).grants;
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
            let at_root = dirs.dir().is_some_and(win::protected_root);
            objects.protected |= produces_protected_root(&exe, p, operands, at_root);
            objects.recursive |= matches!(exe.as_str(), "get-childitem" | "gci" | "ls" | "dir")
                && args.iter().any(|a| win::is_ps_recurse_flag(a));
            objects
                .listed
                .add(Listing::of(&exe, operands, ps, piped, dirs.dir()));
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
            let changes = deletes && (ps || exe.contains('-') || exe == "ri")
                || matches!(
                    exe.as_str(),
                    "clear-content" | "clc" | "move-item" | "mi" | "rename-item" | "rni"
                )
                || (ps && matches!(exe.as_str(), "mv" | "move" | "ren"));
            if piped
                && objects.listed.grants
                && (changes || (ps && listings::changes_objects(&exe, &words)))
            {
                return Some(Finding::SelfRepo);
            }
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
    if (partial && ran) || variables.too_deep {
        review.get_or_insert(Finding::ParserBudgetExceeded);
    }
    review.filter(|_| variables.too_deep || !only_documents)
}
