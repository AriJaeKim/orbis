//! Inspect literal command text without opening a repository or executing a shell.
#![forbid(unsafe_code)]
use super::{deobfuscate, envelope, unicode, Checked, Failure::Invalid, ALLOW, BRANCHES};
use serde_json::Value;

struct Guard<'a> {
    opts: &'a Value,
    current: String,
    unqualified: bool,
}

pub(super) fn is_lookup_only(launcher: &str, opt: &str) -> bool {
    match launcher {
        "command" => {
            opt.starts_with('-') && !opt.starts_with("--") && opt[1..].contains(['v', 'V'])
        }
        "sudo" => {
            matches!(opt, "--list" | "--validate" | "--remove-timestamp")
                || opt.strip_prefix('-').is_some_and(|flags| {
                    flags
                        .chars()
                        .take_while(|c| "nEHSklvK".contains(*c))
                        .any(|c| matches!(c, 'l' | 'v' | 'K'))
                })
        }
        _ => false,
    }
}

type Options = (&'static [&'static str], &'static [&'static str]);

/// Shared flag and value-taking option tables for guards and pipeline stages.
pub(super) fn wrapper_options(exe: &str) -> Options {
    match exe {
        "env" => (
            &[
                "-i",
                "-v",
                "-0",
                "--ignore-environment",
                "--debug",
                "--null",
            ],
            &["-u", "-C", "-a", "--unset", "--chdir", "--argv0"],
        ),
        "time" => (&["-p"], &["-f", "-o", "--format", "--output"]),
        "sudo" => (
            &[
                "-A",
                "-b",
                "-B",
                "-E",
                "-H",
                "-i",
                "-k",
                "-n",
                "-N",
                "-P",
                "-s",
                "-S",
                "--askpass",
                "--background",
                "--login",
                "--non-interactive",
                "--preserve-env",
                "--preserve-groups",
                "--reset-timestamp",
                "--set-home",
                "--shell",
                "--stdin",
            ],
            &[
                "-u",
                "-g",
                "-p",
                "-U",
                "-C",
                "-D",
                "-h",
                "-R",
                "-r",
                "-t",
                "-T",
                "--prompt",
                "--user",
                "--group",
                "--other-user",
                "--close-from",
                "--chdir",
                "--host",
                "--role",
                "--type",
                "--command-timeout",
                "--chroot",
            ],
        ),
        "doas" => (&["-n", "-s", "-L"], &["-u", "-C"]),
        "ionice" => (
            &["-t"],
            &["-c", "-n", "-p", "-P", "-u", "--class", "--classdata"],
        ),
        "stdbuf" => (&[], &["-i", "-o", "-e", "--input", "--output", "--error"]),
        "flock" => (
            &[
                "-n",
                "-s",
                "-x",
                "-e",
                "-u",
                "-o",
                "-F",
                "--nb",
                "--nonblock",
                "--shared",
                "--exclusive",
                "--unlock",
                "--close",
                "--no-fork",
                "--verbose",
            ],
            &["-w", "-E", "--wait", "--timeout", "--conflict-exit-code"],
        ),
        "prlimit" => (&["--verbose"], &["-p", "--pid"]),
        "command" => (&["-p"], &[]),
        "nsenter" => (&["-m", "-u", "-i", "-n", "-p", "-a"], &["-t", "--target"]),
        "runuser" => (
            &[
                "-l",
                "-m",
                "-p",
                "-P",
                "--login",
                "--preserve-environment",
                "--pty",
            ],
            &[
                "-u",
                "-g",
                "-G",
                "-s",
                "--user",
                "--group",
                "--supp-group",
                "--shell",
            ],
        ),
        "pkexec" => (&["--disable-internal-agent"], &["--user"]),
        "screen" => (&["-d", "-m"], &["-S"]),
        "strace" => (&["-f", "-q"], &["-o", "-e"]),
        "taskset" => (
            &["-a", "-c", "-p", "--all-tasks", "--cpu-list", "--pid"],
            &[],
        ),
        "chrt" => (
            &[
                "-a",
                "-b",
                "-d",
                "-f",
                "-i",
                "-o",
                "-r",
                "-R",
                "-v",
                "--all-tasks",
                "--batch",
                "--deadline",
                "--fifo",
                "--idle",
                "--other",
                "--rr",
                "--reset-on-fork",
                "--verbose",
            ],
            &[
                "-T",
                "-D",
                "-P",
                "--sched-runtime",
                "--sched-deadline",
                "--sched-period",
            ],
        ),
        "unshare" => (&["-m", "-n", "-p", "-f", "-r"], &[]),
        "systemd-run" => (&["--user", "--scope", "--wait"], &["--unit"]),
        "exec" => (&["-c", "-l"], &["-a"]),
        "nice" => (&[], &["-n", "--adjustment"]),
        "timeout" => (
            &["-v", "--foreground", "--preserve-status", "--verbose"],
            &["-s", "--signal", "-k", "--kill-after"],
        ),
        "xargs" => (
            &["-0", "-r", "-t", "--null", "--no-run-if-empty"],
            &[
                "-n",
                "-P",
                "-I",
                "-d",
                "--max-args",
                "--max-procs",
                "--delimiter",
            ],
        ),
        "wsl" | "wsl.exe" => (
            &["-e", "--exec"],
            &["-d", "--distribution", "-u", "--user", "--cd"],
        ),
        _ => (&[], &[]),
    }
}

/// Whether a wrapper passes a command string to a shell instead of an argument vector.
pub(super) fn is_command_carrier(exe: &str, args: &[String]) -> bool {
    match exe {
        "runuser" => command_option(exe, args).is_some(),
        "flock" => flock_command(args).is_some(),
        "start" => super::command_context::is_start_process_alias(args),
        _ => false,
    }
}

/// `flock [options] FILE -c COMMAND`: the option follows the lock file.
fn flock_command(args: &[String]) -> Option<String> {
    let rest = wrapper_args("flock", args).unwrap_or_else(|_| fallback_wrapper_tail("flock", args));
    let (first, tail) = rest.split_first()?;
    if first == "--command" {
        return tail.first().cloned();
    }
    if let Some(value) = first.strip_prefix("--command=") {
        return Some(value.to_owned());
    }
    match first.strip_prefix("-c")? {
        "" => tail.first().cloned(),
        attached => Some(attached.to_owned()),
    }
}

/// The `-c`/`--command` value of `su`, `runuser`, and `script`, including attached and
/// bundled forms (`-lc'cmd'`).
fn command_option(exe: &str, args: &[String]) -> Option<String> {
    let takes_value = match exe {
        "script" => "cEIOBTmo",
        "forfiles" => "c",
        _ => "cugGsw",
    };
    let mut vector_form = false;
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        i += 1;
        if arg == "--" && vector_form {
            // `runuser -u USER -- PROGRAM` runs its operands directly.
            return None;
        }
        if let Some(value) = arg
            .strip_prefix("--command=")
            .or_else(|| arg.strip_prefix("--session-command="))
        {
            return Some(value.to_owned());
        }
        if matches!(arg.as_str(), "--command" | "--session-command")
            || arg.eq_ignore_ascii_case("/c")
        {
            return args.get(i).cloned();
        }
        vector_form |= exe == "runuser" && (arg == "--user" || arg.starts_with("--user="));
        if let Some((opt, attached)) = super::command_context::short_value(arg, takes_value) {
            vector_form |= exe == "runuser" && opt == 'u';
            let value = if attached.is_empty() {
                i += 1;
                args.get(i - 1).cloned()
            } else {
                Some(attached.to_owned())
            };
            if opt == 'c' {
                return value;
            }
        }
    }
    None
}

pub(super) fn wrapper_args<'a>(exe: &str, mut args: &'a [String]) -> Checked<&'a [String]> {
    let (flags, values) = wrapper_options(exe);
    while let Some((arg, tail)) = args.split_first() {
        if arg == "--" {
            args = tail;
            break;
        }
        if is_lookup_only(exe, arg) {
            return Ok(&[]);
        }
        if flags.contains(&arg.as_str())
            || (exe == "sudo" && arg.starts_with("--preserve-env="))
            || (exe == "env" && !arg.starts_with('-') && arg.contains('='))
        {
            args = tail;
        } else if values.contains(&arg.as_str()) {
            args = tail.get(1..).ok_or(Invalid)?;
        } else if (exe == "prlimit" && arg.starts_with("--") && arg.contains('='))
            || values.iter().any(|v| {
                arg.strip_prefix(v).is_some_and(|suffix| {
                    !suffix.is_empty() && (v.len() == 2 || suffix.starts_with('='))
                })
            })
        {
            args = tail;
        } else if arg.starts_with('-') && !arg.starts_with("--") && arg.is_ascii() {
            args = tail;
            for (j, _) in arg[1..].char_indices() {
                let key = &arg[j + 1..j + 2];
                if values.iter().any(|v| v.len() == 2 && v.ends_with(key)) {
                    if j + 2 == arg.len() {
                        args = tail.get(1..).ok_or(Invalid)?;
                    }
                    break;
                }
                if !flags.iter().any(|v| v.len() == 2 && v.ends_with(key)) {
                    return Err(Invalid);
                }
            }
        } else if arg.starts_with('-') {
            return Err(Invalid);
        } else {
            break;
        }
    }
    if (exe == "wsl" && args.first().is_some_and(|a| a == "~"))
        || matches!(exe, "timeout" | "flock" | "chroot" | "taskset" | "chrt")
    {
        return args.get(1..).ok_or(Invalid);
    }
    Ok(args)
}

/// Best-effort fallback wrapper peeling when `wrapper_args` rejects an unknown flag:
/// still consumes known value-taking options and positional wrapper args so hardline
/// and self-repo checks inspect the wrapped command instead of downgrading to `ask`.
pub(super) fn fallback_wrapper_tail<'a>(exe: &str, mut args: &'a [String]) -> &'a [String] {
    let (flags, values) = wrapper_options(exe);
    while let Some((arg, tail)) = args.split_first() {
        if arg == "--" {
            args = tail;
            break;
        }
        if flags.contains(&arg.as_str())
            || (exe == "sudo" && arg.starts_with("--preserve-env="))
            || (exe == "env" && !arg.starts_with('-') && arg.contains('='))
        {
            args = tail;
        } else if values.contains(&arg.as_str()) {
            args = tail.get(1..).unwrap_or(&[]);
        } else if arg.starts_with('-') {
            args = tail;
        } else {
            break;
        }
    }
    if (exe == "wsl" && args.first().is_some_and(|a| a == "~"))
        || matches!(exe, "timeout" | "flock" | "chroot" | "taskset" | "chrt")
    {
        return args.get(1..).unwrap_or(&[]);
    }
    args
}

pub(super) fn shell_command(exe: &str, args: &[String]) -> Checked<String> {
    if matches!(exe, "eval" | "iex" | "invoke-expression") {
        return Ok(args.join(" "));
    }
    if exe == "watch" {
        return super::command_context::parse_watch_command(args);
    }
    if exe == "tmux" {
        return super::command_context::parse_tmux_command(args);
    }
    if super::command_context::is_send_keys(exe) {
        return Ok(super::command_context::typed_keys(args));
    }
    if exe == "flock" {
        return Ok(flock_command(args).unwrap_or_default());
    }
    if matches!(exe, "start-process" | "saps" | "start") {
        return super::command_context::parse_start_process_command(args);
    }
    if matches!(exe, "trap" | "script" | "su" | "runuser" | "forfiles") {
        return Ok(match exe {
            "trap" => args
                .iter()
                .find(|a| a.as_str() != "--")
                .cloned()
                .unwrap_or_default(),
            _ => command_option(exe, args).unwrap_or_default(),
        });
    }
    if matches!(
        exe,
        "sh" | "bash" | "dash" | "zsh" | "ksh" | "fish" | "ash" | "csh" | "tcsh" | "source" | "."
    ) {
        let mut it = args.iter();
        let mut here_string = None;
        while let Some(option) = it.next() {
            match option
                .strip_prefix("0<<<")
                .map_or(option.as_str(), |_| &option[1..])
            {
                "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0" => continue,
                "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file" => {
                    it.next().ok_or(Invalid)?;
                }
                "--" => break,
                "<<<" => here_string = Some(it.next().ok_or(Invalid)?.clone()),
                arg if arg.starts_with("<<<") => here_string = Some(arg[3..].to_owned()),
                flag if flag.starts_with('-') && !flag.starts_with("--") && flag.contains('c') => {
                    let mut body = it.next().ok_or(Invalid)?;
                    while body.starts_with('-') {
                        body = it.next().ok_or(Invalid)?;
                    }
                    return Ok(body.clone());
                }
                flag if flag.starts_with(['-', '+']) => {}
                _ => break,
            }
        }
        return Ok(here_string.unwrap_or_default());
    }
    if matches!(exe, "cmd" | "cmd.exe") {
        return Ok(
            super::windows_hardline::extract_windows_carrier_payload(exe, args).unwrap_or_default(),
        );
    }
    if matches!(exe, "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe") {
        return Ok(match super::windows_hardline::ps_invocation(args)? {
            super::windows_hardline::PsInvocation::Command(body) => body.join(" "),
            _ => String::new(),
        });
    }
    let i = args
        .iter()
        .position(|a| matches!(a.as_str(), "-c" | "--command"));
    let Some(i) = i else {
        return Ok(String::new());
    };
    args.get(i + 1).cloned().ok_or(Invalid)
}

impl Guard<'_> {
    fn protected(&self, name: &str) -> bool {
        self.opts["branches"].as_array().is_some_and(|a| {
            a.iter()
                .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(name)))
        })
    }

    fn push(&mut self, args: &[String]) -> Checked<Option<&'static str>> {
        let mut refs = Vec::new();
        let mut it = args.iter();
        let mut options = true;
        while let Some(a) = it.next() {
            if options && a == "--" {
                options = false;
            } else if options && a.starts_with('-') && a.len() > 1 {
                match a.as_str() {
                    "--all" | "--mirror" | "--branches" => return Ok(Some("protected-push")),
                    "-o"
                    | "--push-option"
                    | "--repo"
                    | "--receive-pack"
                    | "--exec"
                    | "--recurse-submodules" => {
                        it.next().ok_or(Invalid)?;
                    }
                    _ => {}
                }
            } else {
                refs.push(a);
            }
        }
        self.unqualified |= refs.len() <= 1;
        for spec in refs.into_iter().skip(1) {
            let target = spec
                .trim_start_matches('+')
                .rsplit(':')
                .next()
                .unwrap_or("");
            let target = target
                .strip_prefix("refs/heads/")
                .or_else(|| target.strip_prefix("heads/"))
                .unwrap_or(target);
            if target.contains('$') {
                return Ok(Some("dynamic-refspec"));
            }
            if self.protected(target) {
                return Ok(Some("protected-push"));
            }
            self.unqualified |= matches!(target, "" | "@" | "HEAD") || target.contains('*');
        }
        Ok(None)
    }

    fn inspect(&mut self, text: &str, depth: usize, ps: bool) -> Checked<Option<&'static str>> {
        if depth > 3 {
            return Err(Invalid);
        }
        let mut sub_budget = deobfuscate::ScanBudget::default();
        for sub in deobfuscate::extract_double_quoted_substitutions(text, ps, &mut sub_budget)? {
            if let Some(rule) = self.inspect(&sub, depth + 1, ps)? {
                return Ok(Some(rule));
            }
        }
        if !ps {
            for hidden in super::heredoc::hidden_commands(text, &mut sub_budget)? {
                if let Some(rule) = self.inspect(&hidden, depth + 1, ps)? {
                    return Ok(Some(rule));
                }
            }
        }
        for body in super::command_policy::stdin_commands(text).0 {
            if let Some(rule) = self.inspect(&body, depth + 1, ps)? {
                return Ok(Some(rule));
            }
        }
        for words in super::shell::split_dialect(text, ps)? {
            let mut args = words.as_slice();
            while args.first().is_some_and(|a| a == ">") {
                args = args.get(2..).ok_or(Invalid)?;
            }
            while let Some((program, tail)) = args.split_first() {
                args = tail;
                let exe = program
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(program)
                    .to_ascii_lowercase();
                match exe.as_str() {
                    "git" | "git.exe" => break,
                    "then" | "else" | "elif" | "do" | "!" | "time" => continue,
                    e if is_command_carrier(e, args) => {
                        let command = shell_command(e, args)?;
                        if let Some(rule) = self.inspect(&command, depth + 1, false)? {
                            return Ok(Some(rule));
                        }
                    }
                    e if super::hardline::is_wrapper(e) => {
                        args = wrapper_args(e, args)?;
                        continue;
                    }
                    "wsl.exe" => {
                        args = wrapper_args(&exe, args)?;
                        continue;
                    }
                    "sh" | "bash" | "dash" | "zsh" | "su" | "fish" | "ash" | "tcsh" | "csh"
                    | "send-keys" | "iex" | "watch" | "trap" | "tmux" | "script" | "su.exe"
                    | "cmd" | "cmd.exe" | "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
                    | "start-process" | "saps" | "eval" => {
                        let command = shell_command(&exe, args)?;
                        if let Some(rule) = self.inspect(
                            &command,
                            depth + 1,
                            matches!(
                                exe.as_str(),
                                "pwsh" | "powershell" | "pwsh.exe" | "powershell.exe"
                            ),
                        )? {
                            return Ok(Some(rule));
                        }
                    }
                    _ if program.split_once('=').is_some_and(|(k, _)| {
                        !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    }) =>
                    {
                        continue;
                    }
                    "echo" | "printf" | "grep" | "rg" | "cat" => {}
                    _ if args.iter().any(|a| mentions_git(a)) => return Err(Invalid),
                    _ => {}
                }
                args = &[];
            }
            while let Some((a, tail)) = args.split_first() {
                if !a.starts_with('-') {
                    break;
                }
                if a == "-c"
                    && tail
                        .first()
                        .is_some_and(|v| v.to_ascii_lowercase().starts_with("alias."))
                {
                    return Ok(Some("dynamic-git-alias"));
                }
                args = if matches!(
                    a.as_str(),
                    "-c" | "-C" | "--work-tree" | "--git-dir" | "--config-env" | "--namespace"
                ) {
                    tail.get(1..).ok_or(Invalid)?
                } else {
                    tail
                };
            }
            let Some((verb, rest)) = args.split_first() else {
                continue;
            };
            match verb.to_ascii_lowercase().as_str() {
                "push" => {
                    if let Some(rule) = self.push(rest)? {
                        return Ok(Some(rule));
                    }
                }
                "commit" if self.protected(&self.current) => return Ok(Some("protected-commit")),
                "checkout" | "switch" if !rest.iter().any(|a| a == "--") => {
                    let i = rest.iter().position(|a| {
                        matches!(
                            a.as_str(),
                            "-b" | "-B" | "-c" | "-C" | "--orphan" | "--create" | "--force-create"
                        )
                    });
                    let target = if let Some(i) = i {
                        rest.get(i + 1)
                    } else {
                        rest.iter().find(|a| !a.starts_with('-') || *a == "-")
                    };
                    if let Some(target) = target {
                        self.current.clone_from(target);
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }
}

// Pre-filter wrapper parsing using complete executable names.
fn mentions_git(text: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || ";|&(){}`'\"".contains(c))
        .any(|word| {
            let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
            base.eq_ignore_ascii_case("git") || base.eq_ignore_ascii_case("git.exe")
        })
}

pub(super) fn evaluate(text: &str, opts: &Value, ps: bool) -> Checked<String> {
    let invisible = unicode::has_invisible_or_bidi(text);
    let mut deobf = deobfuscate::deobfuscated_variants(text)?;
    if ps {
        let win_var = super::command_context::windows_variant(text);
        if win_var != text && !deobf.contains(&win_var) {
            deobf.push(win_var);
        }
    }
    let any_mentions_git = |s: &str| {
        mentions_git(s) || (s.contains(['\'', '"']) && mentions_git(&s.replace(['\'', '"'], "")))
    };
    if !text.contains('\0')
        && !invisible
        && !any_mentions_git(text)
        && !deobf.iter().any(|v| any_mentions_git(v))
    {
        return Ok(ALLOW.into());
    }
    let message = opts["message"].as_str().unwrap_or("");
    let configured_action = opts["action"].as_str().ok_or(Invalid)?;
    if text.contains('\0') {
        for sep in ["", " "] {
            let mut guard = Guard {
                opts,
                current: String::new(),
                unqualified: false,
            };
            if let (Ok(Some(rule)), "deny") = (
                guard.inspect(&text.replace('\0', sep), 0, ps),
                configured_action,
            ) {
                return Ok(envelope(BRANCHES, "deny", rule, message));
            }
        }
        return Err(Invalid);
    }
    let mut unqualified = false;
    let mut saw_invalid = false;
    for candidate in std::iter::once(text).chain(deobf.iter().map(String::as_str)) {
        if !any_mentions_git(candidate) {
            continue;
        }
        let mut guard = Guard {
            opts,
            current: String::new(),
            unqualified: false,
        };
        match guard.inspect(candidate, 0, ps) {
            Ok(Some(rule @ ("dynamic-git-alias" | "dynamic-refspec"))) => {
                return Ok(envelope(BRANCHES, "ask", rule, message))
            }
            Ok(Some(rule)) => return Ok(envelope(BRANCHES, configured_action, rule, message)),
            Ok(None) => unqualified |= guard.unqualified,
            Err(super::Failure::ParserBudgetExceeded) => {
                return Err(super::Failure::ParserBudgetExceeded);
            }
            Err(Invalid) => saw_invalid = true,
        }
    }
    if saw_invalid {
        return Err(Invalid);
    }
    if invisible {
        return Ok(envelope(
            BRANCHES,
            "ask",
            "invisible-control",
            "Hidden Unicode control in shell input.",
        ));
    }
    let action = opts["unqualified_push"].as_str().ok_or(Invalid)?;
    if unqualified && action != "allow" {
        return Ok(envelope(BRANCHES, action, "unqualified-push", message));
    }
    Ok(ALLOW.into())
}
