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
            &[
                "-0",
                "-r",
                "-t",
                "-i",
                "-p",
                "-x",
                "--null",
                "--no-run-if-empty",
                "--replace",
                "--interactive",
                "--exit",
            ],
            &[
                "-n",
                "-P",
                "-I",
                "-d",
                "-L",
                "-E",
                "-s",
                "-a",
                "--max-args",
                "--max-procs",
                "--delimiter",
                "--max-lines",
                "--eof",
                "--max-chars",
                "--arg-file",
                "--replace",
            ],
        ),
        "wsl" | "wsl.exe" => (
            &["-e", "--exec"],
            &[
                "-d",
                "--distribution",
                "-u",
                "--user",
                "--cd",
                "--shell-type",
            ],
        ),
        _ => (&[], &[]),
    }
}

/// Whether a wrapper passes a command string to a shell instead of an argument vector.
pub(super) fn is_command_carrier(exe: &str, args: &[String]) -> bool {
    match exe {
        "env" => super::hardline::extract_env_split_payload(args).is_some(),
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
    if (matches!(exe, "wsl" | "wsl.exe") && args.first().is_some_and(|a| a == "~"))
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
    if (matches!(exe, "wsl" | "wsl.exe") && args.first().is_some_and(|a| a == "~"))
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
    if exe == "env" {
        return Ok(super::hardline::extract_env_split_payload(args).unwrap_or_default());
    }
    if exe == "watch" {
        return super::command_context::parse_watch_command(args);
    }
    if exe == "tmux" {
        return super::tmux::parse_tmux_command(args);
    }
    if super::tmux::is_send_keys(exe) {
        return Ok(super::tmux::typed_keys(args));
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
        let mut saw_c = false;
        let mut first_operand: Option<String> = None;
        while let Some(option) = it.next() {
            match option
                .strip_prefix("0<<<")
                .map_or(option.as_str(), |_| &option[1..])
            {
                "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0" => continue,
                "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file" => {
                    it.next().ok_or(Invalid)?;
                }
                "--" | "-" => {
                    first_operand = it.next().cloned();
                    break;
                }
                "<<<" => here_string = Some(it.next().ok_or(Invalid)?.clone()),
                arg if arg.starts_with("<<<") => here_string = Some(arg[3..].to_owned()),
                flag if flag.starts_with(['-', '+']) => {
                    if flag.starts_with('-') && !flag.starts_with("--") && flag[1..].contains('c') {
                        saw_c = true;
                    }
                    if !flag.starts_with("--") && flag.ends_with(['o', 'O']) {
                        it.next().ok_or(Invalid)?;
                    }
                }
                operand => {
                    first_operand = Some(operand.to_owned());
                    break;
                }
            }
        }
        if saw_c {
            return first_operand.ok_or(Invalid);
        }
        return Ok(here_string.unwrap_or_default());
    }
    if matches!(exe, "cmd" | "cmd.exe") {
        return Ok(
            super::windows_hardline::extract_windows_carrier_payload(exe, args).unwrap_or_default(),
        );
    }
    if matches!(exe, "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe") {
        return match super::windows_hardline::ps_invocation(args)? {
            super::windows_hardline::PsInvocation::Command(inline, body) => {
                let mut parts: Vec<&str> = inline.into_iter().collect();
                parts.extend(body.iter().map(String::as_str));
                Ok(parts.join(" "))
            }
            super::windows_hardline::PsInvocation::Encoded => {
                super::windows_hardline::extract_encoded_ps_payload(args).ok_or(Invalid)
            }
            super::windows_hardline::PsInvocation::File(_, _) => Ok(String::new()),
        };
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
    fn inspect_words(&mut self, words: &[String], depth: usize, ps: bool) -> Checked<Option<&'static str>> {
        let mut args = words;
        while let Some((first, tail)) = args.split_first() {
            if first == ">" {
                args = tail.get(1..).ok_or(Invalid)?;
            } else if let Some((before, after)) = first.split_once('<') {
                if !before.bytes().all(|b| b.is_ascii_digit()) {
                    break;
                }
                args = if after.trim_start_matches(['<', '>', '&']).is_empty() {
                    tail.get(1..).ok_or(Invalid)?
                } else {
                    tail
                };
            } else {
                break;
            }
        }
        while let Some((program, tail)) = args.split_first() {
            args = tail;
            let clean_prog = super::git_branches::strip_input_redirect(program);
            let exe = clean_prog
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(clean_prog)
                .to_ascii_lowercase();
            match exe.as_str() {
                "git" | "git.exe" => break,
                e if super::hardline::is_shell_keyword(e) || e == "time" => continue,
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
                "sh" | "bash" | "dash" | "zsh" | "ksh" | "su" | "fish" | "ash" | "tcsh" | "csh"
                | "send-keys" | "iex" | "invoke-expression" | "watch" | "trap" | "tmux"
                | "script" | "su.exe" | "cmd" | "cmd.exe" | "powershell" | "powershell.exe"
                | "pwsh" | "pwsh.exe" | "start-process" | "saps" | "eval" | "forfiles" => {
                    let command = shell_command(&exe, args)?;
                    if let Some(rule) = self.inspect(
                        &command,
                        depth + 1,
                        matches!(
                            exe.as_str(),
                            "pwsh"
                                | "powershell"
                                | "pwsh.exe"
                                | "powershell.exe"
                                | "iex"
                                | "invoke-expression"
                        ),
                    )? {
                        return Ok(Some(rule));
                    }
                }
                e if super::tmux::is_send_keys(e) => {
                    let command = shell_command(e, args)?;
                    if let Some(rule) = self.inspect(&command, depth + 1, false)? {
                        return Ok(Some(rule));
                    }
                }
                _ if clean_prog.split_once('=').is_some_and(|(k, _)| {
                    !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                }) =>
                {
                    continue;
                }
                _ if (clean_prog.contains(['$', '{'])
                    || super::command_policy::is_glob_program(clean_prog, ps))
                    && args
                        .first()
                        .is_some_and(|next| super::git_branches::is_git_write_verb(next)) =>
                {
                    return Ok(Some("dynamic-git-command"));
                }
                "echo" | "printf" | "grep" | "rg" | "cat" => {}
                _ if args.iter().any(|a| super::git_branches::mentions_git(a)) => {
                    return Err(Invalid);
                }
                _ => {}
            }
            args = &[];
        }
        let opts = self.opts;
        let protected = |name: &str| {
            opts["branches"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(name)))
            })
        };
        super::git_branches::check_git_invocation(
            args,
            &protected,
            &mut self.current,
            &mut self.unqualified,
        )
    }

    fn inspect(&mut self, text: &str, depth: usize, ps: bool) -> Checked<Option<&'static str>> {
        if depth > 3 {
            return Err(Invalid);
        }
        let text_owned;
        let text = if depth > 0 && !ps && text.contains("<<") {
            text_owned = super::heredoc::mask_inert_heredoc_bodies(text)?;
            text_owned.as_str()
        } else {
            text
        };
        let entry_current = self.current.clone();
        let mut sub_budget = deobfuscate::ScanBudget::default();
        for sub in deobfuscate::extract_double_quoted_substitutions(text, ps, &mut sub_budget)? {
            if let Some(rule) = self.inspect(&sub, depth + 1, ps)? {
                return Ok(Some(rule));
            }
        }
        if !ps {
            for hidden in super::heredoc::hidden_commands(text, &mut sub_budget)? {
                let mut sub_guard = Guard {
                    opts: self.opts,
                    current: entry_current.clone(),
                    unqualified: false,
                };
                let res = sub_guard.inspect(&hidden, depth + 1, ps)?;
                self.unqualified |= sub_guard.unqualified;
                if let Some(rule) = res {
                    return Ok(Some(rule));
                }
            }
        }
        for body in super::command_policy::stdin_commands(text, ps).0 {
            if let Some(rule) = self.inspect(&body, depth + 1, ps)? {
                return Ok(Some(rule));
            }
        }
        let mut ask_rule: Option<&'static str> = None;
        for raw_words in super::shell::split_dialect(text, ps)? {
            let expanded = if raw_words.iter().any(|w| w.contains('{')) {
                super::command_context::expand(&raw_words)?
            } else {
                raw_words.clone()
            };
            let before_cmd = self.current.clone();
            let mut primary_err = None;
            match self.inspect_words(&expanded, depth, ps) {
                Ok(Some(rule)) if !is_ask_rule(rule) => return Ok(Some(rule)),
                Ok(Some(rule)) => {
                    ask_rule.get_or_insert(rule);
                }
                Ok(None) => {}
                Err(e) => primary_err = Some(e),
            }
            if raw_words.len() > 1 && raw_words[0].contains('{') {
                let first_choices = super::command_context::expand(&raw_words[..1])?;
                if first_choices.len() > 1 {
                    let rest_expanded = super::command_context::expand(&raw_words[1..])?;
                    let mut seen_first = std::collections::HashSet::new();
                    let after_primary = self.current.clone();
                    for choice in first_choices {
                        if !seen_first.insert(choice.clone()) {
                            continue;
                        }
                        self.current.clone_from(&before_cmd);
                        let mut alt = Vec::with_capacity(1 + rest_expanded.len());
                        alt.push(choice);
                        alt.extend(rest_expanded.iter().cloned());
                        if let Some(rule) = self.inspect_words(&alt, depth, ps)? {
                            if !is_ask_rule(rule) {
                                return Ok(Some(rule));
                            }
                            ask_rule.get_or_insert(rule);
                        }
                    }
                    self.current = after_primary;
                }
            }
            if let Some(e) = primary_err {
                return Err(e);
            }
        }
        if text.contains("$(") || (!ps && text.contains('`')) {
            let collapsed = super::git_branches::collapse_subst_placeholders(text, ps);
            if collapsed != text {
                let mut sub_guard = Guard {
                    opts: self.opts,
                    current: entry_current,
                    unqualified: false,
                };
                for words in super::shell::split_dialect(&collapsed, ps)? {
                    if let Some(rule) = sub_guard.inspect_words(&words, depth, ps)? {
                        if !is_ask_rule(rule) {
                            return Ok(Some(rule));
                        }
                        ask_rule.get_or_insert(rule);
                    }
                }
                self.unqualified |= sub_guard.unqualified;
            }
        }
        Ok(ask_rule)
    }
}

fn is_ask_rule(rule: &str) -> bool {
    matches!(
        rule,
        "dynamic-git-alias" | "dynamic-refspec" | "dynamic-git-verb" | "dynamic-git-command"
    )
}

pub(super) fn evaluate(text: &str, opts: &Value, ps: bool) -> Checked<String> {
    let invisible = unicode::has_invisible_or_bidi(text);
    let masked = super::heredoc::mask_inert_heredoc_bodies(text)?;
    let mut deobf = deobfuscate::deobfuscated_variants(&masked)?;
    if ps || masked.contains(['^', '`']) {
        let win_var = super::command_context::windows_variant(&masked);
        if win_var != masked && !deobf.contains(&win_var) {
            deobf.push(win_var);
        }
    }
    if !masked.contains('\0')
        && !invisible
        && !super::git_branches::needs_branch_inspection(&masked)
        && !deobf
            .iter()
            .any(|v| super::git_branches::needs_branch_inspection(v))
    {
        return Ok(ALLOW.into());
    }
    let message = opts["message"].as_str().unwrap_or("");
    let configured_action = opts["action"].as_str().ok_or(Invalid)?;
    if masked.contains('\0') {
        for sep in ["", " "] {
            let mut guard = Guard {
                opts,
                current: String::new(),
                unqualified: false,
            };
            if let (Ok(Some(rule)), "deny") = (
                guard.inspect(&masked.replace('\0', sep), 0, ps),
                configured_action,
            ) {
                return Ok(envelope(BRANCHES, "deny", rule, message));
            }
        }
        return Err(Invalid);
    }
    let mut unqualified = false;
    let mut saw_invalid = false;
    let mut ask_rule: Option<&'static str> = None;
    for candidate in std::iter::once(masked.as_str()).chain(deobf.iter().map(String::as_str)) {
        if !super::git_branches::needs_branch_inspection(candidate) {
            continue;
        }
        let mut guard = Guard {
            opts,
            current: String::new(),
            unqualified: false,
        };
        match guard.inspect(candidate, 0, ps) {
            Ok(Some(rule)) if is_ask_rule(rule) => {
                ask_rule.get_or_insert(rule);
            }
            Ok(Some(rule)) => return Ok(envelope(BRANCHES, configured_action, rule, message)),
            Ok(None) => unqualified |= guard.unqualified,
            Err(super::Failure::ParserBudgetExceeded) => {
                return Err(super::Failure::ParserBudgetExceeded);
            }
            Err(Invalid) => saw_invalid = true,
        }
    }
    if let Some(rule) = ask_rule {
        return Ok(envelope(BRANCHES, "ask", rule, message));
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
