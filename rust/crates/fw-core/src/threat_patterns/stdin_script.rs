//! Finds commands that run a script they are not given as an argument, such as
//! `bash <<EOF`, `cat <<EOF | sh`, `eval "$(cat <<EOF ...)"` or `cat > f <<EOF` before
//! `bash f`. When a command line holds one, the heredocs in that line are inspected as
//! commands too.
//!
//! Text can reach a shell through groups, loops, variables, files and descriptors. All
//! heredocs in the line therefore count, not only those that visibly feed it.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use super::{
    balanced::is_assignment,
    budget::Seen,
    cred_read::{MAX_SUBSHELL_DEPTH, consume_wrapper, exe_name, extract_nested_shell_body},
    readings::lex_posix,
    shell::{Budget, CommandSegment, lex},
    shell_args::{
        PowerShellSource, ShellSource, after_dashes, is_posix_shell, is_powershell,
        powershell_args, shell_args, sourced_file, su_args,
    },
    words::{is_output_redirect, strip_redirects},
};

/// How a heredoc body has to be read when it is run.
#[derive(Clone, Copy, Debug, Default)]
struct Dialects {
    posix: bool,
    powershell: bool,
}

impl Dialects {
    const POSIX: Self = Self {
        posix: true,
        powershell: false,
    };
    const POWERSHELL: Self = Self {
        posix: false,
        powershell: true,
    };

    fn or(self, other: Self) -> Self {
        Self {
            posix: self.posix || other.posix,
            powershell: self.powershell || other.powershell,
        }
    }

    fn any(self) -> bool {
        self.posix || self.powershell
    }
}

/// Programs that run the command in their later arguments.
fn starts_program(exe: &str) -> bool {
    matches!(
        exe,
        "chroot"
            | "runuser"
            | "unshare"
            | "nsenter"
            | "setpriv"
            | "winpty"
            | "script"
            | "strace"
            | "ltrace"
            | "systemd-run"
            | "firejail"
            | "coproc"
            | "builtin"
            | "parallel"
            | "find"
            | "env"
            | "xargs"
    )
}

/// Names of the files that a command line writes. A shell that runs one of them may
/// run a heredoc, as in `cat > x.sh <<EOF ...` and then `bash x.sh`.
#[derive(Default)]
struct Written {
    names: BTreeSet<String>,
    /// The name of a written file depends on a variable or a pattern.
    any_name: bool,
    /// Texts that were searched for such files.
    seen: Seen,
    /// Texts that were searched for programs that run a script.
    searched: Seen,
}

/// The last part of a path, which stays the same after `cd` or in another notation.
fn file_name(path: &str) -> String {
    let name = path
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next();
    name.unwrap_or_default().to_ascii_lowercase()
}

impl Written {
    fn by(commands: &[CommandSegment]) -> Self {
        let mut written = Self::default();
        written.add(commands, 0);
        written
    }

    fn add_file(&mut self, path: &str) {
        let name = file_name(path);
        if name.is_empty() || is_device(path) {
            return;
        }
        // The last part of `${x%/*}` or `$(cat a/b)` is not a name either.
        self.any_name |= is_pattern(&name) || (is_expansion(path) && name.contains(['}', ')']));
        self.names.insert(name);
    }

    fn add(&mut self, commands: &[CommandSegment], depth: usize) {
        for command in commands {
            let (words, quoted) = (&command.words, &command.quoted);
            for (i, word) in words.iter().enumerate() {
                if !quoted[i]
                    && is_output_redirect(word)
                    && let Some(target) = words.get(i + 1)
                {
                    self.add_file(target);
                }
            }
            let (words, _) = strip_redirects(words, quoted);
            for (i, word) in words.iter().enumerate() {
                let (exe, args) = (exe_name(word), &words[i + 1..]);
                let files = args.iter().filter(|arg| !arg.starts_with('-'));
                match exe.as_str() {
                    // A copy or a new name of a written file is one too.
                    "tee" | "tee-object" | "sponge" | "cp" | "mv" | "ln" | "install"
                    | "set-content" | "add-content" | "out-file" => {
                        files.for_each(|file| self.add_file(file));
                    }
                    "dd" => {
                        let files = files.filter_map(|arg| arg.strip_prefix("of="));
                        files.for_each(|file| self.add_file(file));
                    }
                    _ => {}
                }
                if depth < MAX_SUBSHELL_DEPTH
                    && let Some(body) = extract_nested_shell_body(&exe, args)
                {
                    self.add_text(&body, depth + 1);
                }
            }
            if depth < MAX_SUBSHELL_DEPTH {
                for sub in &command.double_quoted_subs {
                    self.add_text(sub, depth + 1);
                }
            }
        }
    }

    fn add_text(&mut self, text: &str, depth: usize) {
        if self.seen.insert(depth, false, text)
            && let Ok(lexed) = lex_posix(text, &mut Budget::default(), &mut None, None)
        {
            self.add(&lexed.cmds, depth);
        }
    }

    /// `path` may name a written file. The value of a variable or a pattern is unknown.
    fn has(&self, path: &str) -> bool {
        !self.names.is_empty() && (self.any_name || is_pattern(path) || self.lists(path))
    }

    /// The program `path` may be a written file. A name without a slash is searched for
    /// in `PATH`, so unless it is known only an expansion can stand for a file.
    fn has_program(&self, path: &str) -> bool {
        self.lists(path) || ((path.contains('/') || is_expansion(path)) && self.has(path))
    }

    fn lists(&self, path: &str) -> bool {
        self.names.contains(&file_name(path))
    }

    /// A shell that is given `operand` as its script runs a heredoc.
    fn feeds(&self, operand: &str) -> bool {
        is_stream(operand) || self.has(operand)
    }
}

/// What is written there cannot be started later, unlike a file in `/dev/shm`.
fn is_device(path: &str) -> bool {
    path.strip_prefix("/dev/").is_some_and(|name| {
        let dir = name.split_once('/').map(|(dir, _)| dir);
        dir.is_none_or(|dir| matches!(dir, "fd" | "pts" | "tcp" | "udp")) && !name.contains("..")
    })
}

/// Standard input or a descriptor.
fn is_stream(operand: &str) -> bool {
    operand == "-"
        || operand.starts_with("/dev/")
        || operand.starts_with("/proc/")
        || operand.starts_with("<(")
}

fn is_expansion(word: &str) -> bool {
    word.contains(['$', '\x60'])
}

/// The shell replaces `word` or parts of it.
fn is_pattern(word: &str) -> bool {
    is_expansion(word) || word.contains(['*', '?', '['])
}

/// How a file is read when it is started by its name.
fn script_dialect(path: &str) -> Dialects {
    if file_name(path).ends_with(".ps1") {
        Dialects::POWERSHELL
    } else {
        Dialects::POSIX
    }
}

/// A shell with these arguments takes commands from a stream or a written file.
fn shell_reads_stream(exe: &str, args: &[String], written: &Written, depth: usize) -> Dialects {
    let args = if exe == "su" {
        su_args(args).shell
    } else {
        shell_args(exe, args)
    };
    if args.startup.is_some_and(|file| written.feeds(file)) {
        return Dialects::POSIX;
    }
    let init = args.init.iter();
    let init = init.fold(Dialects::default(), |found, text| {
        found.or(text_runs(text, false, written, depth + 1))
    });
    init.or(match args.source {
        // `sh -c "$(cat <<EOF ...)"`
        ShellSource::Command(Some(body)) if !body.trim_start().starts_with(['$', '\x60']) => {
            text_runs(body, false, written, depth + 1)
        }
        // `xargs sh -c {}`: the lexer reads the braces as an empty group.
        ShellSource::Command(_) | ShellSource::Input => Dialects::POSIX,
        ShellSource::Script(file) if written.feeds(file) => Dialects::POSIX,
        ShellSource::Script(_) => Dialects::default(),
    })
}

fn powershell_reads_stream(
    exe: &str,
    args: &[String],
    written: &Written,
    depth: usize,
) -> Dialects {
    let from_input = |script: &[String]| {
        let reads = |word: &String| {
            let word = word.to_ascii_lowercase();
            ["$input", "[console]::in", "openstandardinput"]
                .iter()
                .any(|name| word.contains(name))
        };
        let first = script.first().is_none_or(|first| written.feeds(first));
        if first || script.iter().any(reads) {
            Dialects::POWERSHELL
        } else {
            // The shells it starts have the same input, as in `pwsh -c 'pwsh'`.
            let text = script.join(" ");
            let posix = text_runs(&text, false, written, depth + 1);
            posix.or(text_runs(&text, true, written, depth + 1))
        }
    };
    let args = powershell_args(exe, args);
    let sources = [Some(args.source), args.later].into_iter().flatten();
    sources.fold(Dialects::default(), |found, source| {
        found.or(match source {
            PowerShellSource::Command(script) | PowerShellSource::File(script) => {
                from_input(script)
            }
            PowerShellSource::Encoded => Dialects::default(),
            PowerShellSource::Input => Dialects::POWERSHELL,
        })
    })
}

/// `text`, passed to a shell as an argument, runs a script from elsewhere.
fn text_runs(text: &str, powershell: bool, written: &Written, depth: usize) -> Dialects {
    if depth > MAX_SUBSHELL_DEPTH || !written.searched.insert(depth, powershell, text) {
        return Dialects::default();
    }
    let mut budget = Budget::default();
    let commands = if powershell {
        lex(text, &mut budget, &mut None, true, true)
    } else {
        lex_posix(text, &mut budget, &mut None, None).map(|lexed| lexed.cmds)
    };
    commands.map_or(Dialects::default(), |commands| {
        commands_run(&commands, written, depth)
    })
}

fn command_runs(command: &CommandSegment, written: &Written, depth: usize) -> Dialects {
    let (words, quoted) = strip_redirects(&command.words, &command.quoted);
    let mut at = 0;
    while let Some(word) = words.get(at) {
        if is_assignment(word) {
            // Shells run the file these name before anything else.
            let startup = ["BASH_ENV=", "ENV="]
                .iter()
                .find_map(|name| word.strip_prefix(name));
            if startup.is_some_and(|file| written.feeds(file)) {
                return Dialects::POSIX;
            }
            at += 1;
            continue;
        }
        if !quoted[at]
            && matches!(
                word.to_ascii_lowercase().as_str(),
                "if" | "then" | "else" | "elif" | "do" | "!" | "while" | "until" | "time"
            )
        {
            at += 1;
            continue;
        }
        let (exe, args) = (exe_name(word), &words[at + 1..]);
        let text = |text: &str| text_runs(text, false, written, depth + 1);
        let mut runs = match exe.as_str() {
            _ if is_posix_shell(&exe) || exe == "su" => {
                return shell_reads_stream(&exe, args, written, depth);
            }
            _ if is_powershell(&exe) => powershell_reads_stream(&exe, args, written, depth),
            // `./x.sh`, after `chmod +x` or over an old script
            _ if written.has_program(word) => script_dialect(word),
            "eval" if args.iter().any(|arg| is_expansion(arg)) => Dialects::POSIX,
            "eval" => text(&after_dashes(args).join(" ")),
            "source" | "." => match sourced_file(args) {
                (Some(file), _) if written.feeds(file) => script_dialect(file),
                (_, known) if known => Dialects::default(),
                _ => Dialects::POSIX,
            },
            // These take commands, one on each line.
            "parallel" | "at" | "batch" => Dialects::POSIX,
            // `while read line; do $line; done`
            _ if exe.len() > 1
                && exe.starts_with('$')
                && exe[1..]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_{}".contains(&b)) =>
            {
                Dialects::POSIX
            }
            _ if word.starts_with("$(") && word.contains("<<") => Dialects::POSIX,
            _ => Dialects::default(),
        };
        if starts_program(&exe) {
            for (i, arg) in args.iter().enumerate() {
                let inner = exe_name(arg);
                if is_posix_shell(&inner) {
                    // `xargs sh -c` receives the script as an argument.
                    let rest = &args[i + 1..];
                    let from_input = exe == "xargs"
                        && rest.last().is_none_or(|last| {
                            last.starts_with('-') || last.contains("{}") || last == "%"
                        });
                    runs = runs.or(if from_input {
                        Dialects::POSIX
                    } else {
                        shell_reads_stream(&inner, rest, written, depth)
                    });
                } else if is_powershell(&inner) {
                    runs = runs.or(Dialects::POWERSHELL);
                } else if written.has_program(arg) {
                    runs = runs.or(script_dialect(arg));
                }
            }
        }
        if runs.any() {
            return runs;
        }
        let Some(next) = consume_wrapper(&exe, &words, at + 1) else {
            return runs;
        };
        if next >= words.len() {
            // `sudo -s`, `sudo -i` and `wsl` start a shell when no program follows.
            let shell = matches!(exe.as_str(), "sudo" | "doas" | "wsl") && next == words.len();
            return if shell { Dialects::POSIX } else { runs };
        }
        at = next;
    }
    Dialects::default()
}

fn commands_run(commands: &[CommandSegment], written: &Written, depth: usize) -> Dialects {
    commands.iter().fold(Dialects::default(), |found, command| {
        let inner = command.double_quoted_subs.iter();
        inner.fold(
            found.or(command_runs(command, written, depth)),
            |found, sub| found.or(text_runs(sub, false, written, depth + 1)),
        )
    })
}

/// Heredocs inside the substitutions of `commands`. Those of `commands` itself are
/// already known to the caller.
fn nested_heredocs(commands: &[CommandSegment], depth: usize, seen: &Seen, out: &mut Vec<String>) {
    if depth > MAX_SUBSHELL_DEPTH {
        return;
    }
    for sub in commands
        .iter()
        .flat_map(|command| &command.double_quoted_subs)
    {
        if !sub.contains("<<") || !seen.insert(depth, false, sub) {
            continue;
        }
        let lexed = lex_posix(sub, &mut Budget::default(), &mut None, None);
        if let Ok(lexed) = lexed {
            nested_heredocs(&lexed.cmds, depth + 1, seen, out);
            out.extend(lexed.heredocs);
        }
    }
}

/// Adds the heredocs in a command line to the commands to inspect when something
/// in that line runs a script it is not given as an argument.
pub(super) fn add_heredoc_scripts(commands: &mut [CommandSegment], mut heredocs: Vec<String>) {
    let nested = |c: &CommandSegment| c.double_quoted_subs.iter().any(|sub| sub.contains("<<"));
    if heredocs.is_empty() && !commands.iter().any(nested) {
        return;
    }
    let runs = commands_run(commands, &Written::by(commands), 0);
    if !runs.any() {
        return;
    }
    nested_heredocs(commands, 0, &Seen::default(), &mut heredocs);
    let Some(last) = commands.last_mut() else {
        return;
    };
    let mut added = BTreeSet::new();
    heredocs.retain(|body| added.insert(body.clone()));
    for body in heredocs {
        if runs.powershell {
            let body = body.replace('\'', "'\"'\"'");
            last.double_quoted_subs
                .push(format!("pwsh -Command '{body}'"));
        }
        if runs.posix {
            last.double_quoted_subs.push(body);
        }
    }
}

/// The text a program receives from an unquoted heredoc, before expansions.
pub(super) fn unescape_heredoc(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.peek() {
            Some('\n') if c == '\\' => {
                chars.next();
            }
            Some(&next @ ('$' | '\x60' | '\\')) if c == '\\' => {
                chars.next();
                out.push(next);
            }
            _ => out.push(c),
        }
    }
    out
}
